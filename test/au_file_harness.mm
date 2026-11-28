// Build & run from retrowave root:
// clang++ -std=c++17 -O2 -Iau-wrapper \
//   -framework CoreAudio -framework AudioToolbox -framework Foundation \
//   test/au_file_harness.mm target/release/libretrowave_au_bridge.a -o test/au_file_harness
// ./test/au_file_harness /path/to/track.wav [bands=8]

#import <AudioToolbox/AudioToolbox.h>
#import <Foundation/Foundation.h>
#include "KittAuBridge.h"
#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <vector>

struct FileStreamContext {
    ExtAudioFileRef extFile = nullptr;
    UInt32 channels = 2;
    UInt32 pullCount = 0;
    UInt64 totalFramesPulled = 0;
    bool eofReached = false;
    OSStatus lastReadStatus = noErr;
};

static OSStatus FileRenderCallback(void *inRefCon,
                                   AudioUnitRenderActionFlags *ioActionFlags,
                                   const AudioTimeStamp *inTimeStamp,
                                   UInt32 inBusNumber,
                                   UInt32 inNumberFrames,
                                   AudioBufferList *ioData) {
    (void)inTimeStamp;
    (void)inBusNumber;

    FileStreamContext *ctx = static_cast<FileStreamContext *>(inRefCon);
    if (!ctx || !ctx->extFile || !ioData) {
        return kAudioUnitErr_InvalidPropertyValue;
    }

    UInt32 framesToRead = inNumberFrames;
    for (UInt32 i = 0; i < ioData->mNumberBuffers; i++) {
        AudioBuffer *buf = &ioData->mBuffers[i];
        if (!buf->mData) {
            continue;
        }
        UInt32 maxFrames = buf->mDataByteSize / (UInt32)sizeof(float);
        if (maxFrames < framesToRead) {
            framesToRead = maxFrames;
        }
        std::memset(buf->mData, 0, framesToRead * sizeof(float));
    }

    if (ctx->eofReached || framesToRead == 0) {
        if (ioActionFlags) {
            *ioActionFlags |= kAudioUnitRenderAction_OutputIsSilence;
        }
        for (UInt32 i = 0; i < ioData->mNumberBuffers; i++) {
            if (ioData->mBuffers[i].mData && ioData->mBuffers[i].mDataByteSize > 0) {
                std::memset(ioData->mBuffers[i].mData, 0, ioData->mBuffers[i].mDataByteSize);
            }
        }
        ctx->pullCount += 1;
        return noErr;
    }

    UInt32 ioFrames = framesToRead;
    OSStatus err = ExtAudioFileRead(ctx->extFile, &ioFrames, ioData);
    ctx->lastReadStatus = err;
    if (err != noErr) {
        return err;
    }

    if (ioFrames < framesToRead) {
        ctx->eofReached = true;
        for (UInt32 i = 0; i < ioData->mNumberBuffers; i++) {
            AudioBuffer *buf = &ioData->mBuffers[i];
            if (!buf->mData) {
                continue;
            }
            UInt32 startByte = ioFrames * (UInt32)sizeof(float);
            UInt32 totalBytes = framesToRead * (UInt32)sizeof(float);
            if (totalBytes > startByte) {
                std::memset(static_cast<uint8_t *>(buf->mData) + startByte, 0, totalBytes - startByte);
            }
            buf->mDataByteSize = totalBytes;
        }
    } else {
        for (UInt32 i = 0; i < ioData->mNumberBuffers; i++) {
            if (ioData->mBuffers[i].mData) {
                ioData->mBuffers[i].mDataByteSize = framesToRead * (UInt32)sizeof(float);
            }
        }
    }

    ctx->pullCount += 1;
    ctx->totalFramesPulled += ioFrames;
    return noErr;
}

static AudioStreamBasicDescription MakeNonInterleavedFloatASBD(Float64 sampleRate, UInt32 channels) {
    AudioStreamBasicDescription asbd;
    std::memset(&asbd, 0, sizeof(asbd));
    asbd.mSampleRate = sampleRate;
    asbd.mFormatID = kAudioFormatLinearPCM;
    asbd.mFormatFlags = kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked | kAudioFormatFlagIsNonInterleaved;
    asbd.mBytesPerPacket = sizeof(float);
    asbd.mFramesPerPacket = 1;
    asbd.mBytesPerFrame = sizeof(float);
    asbd.mChannelsPerFrame = channels;
    asbd.mBitsPerChannel = 32;
    return asbd;
}

static void CheckStatus(OSStatus status, const char *step, bool &allPassed) {
    if (status != noErr) {
        std::fprintf(stderr, "[FAIL] %s: OSStatus = %d\n", step, (int)status);
        allPassed = false;
    } else {
        std::printf("[PASS] %s\n", step);
    }
}

static void PrintMeterRow(int blockIdx,
                          double secStart,
                          double secEnd,
                          AuAnalyzerHandle *probe,
                          size_t bands,
                          bool &allPassed) {
    std::vector<float> levels(bands, 0.0f);
    std::vector<float> peaks(bands, 0.0f);
    size_t count = kitt_au_read_norm_meters(probe, levels.data(), peaks.data(), bands);
    size_t n = std::min(count, bands);

    float maxLvl = 0.0f;
    float maxPk = 0.0f;
    for (size_t i = 0; i < n; i++) {
        if (!std::isfinite(levels[i]) || !std::isfinite(peaks[i])) {
            allPassed = false;
        }
        if (levels[i] > maxLvl) maxLvl = levels[i];
        if (peaks[i] > maxPk) maxPk = peaks[i];
    }

    std::printf("  blk %02d [%.2fs-%.2fs] max_lvl=%.3f max_pk=%.3f | ",
                blockIdx, secStart, secEnd, maxLvl, maxPk);
    for (size_t i = 0; i < n; i++) {
        std::printf("b%zu=%.2f%s", i, levels[i], (i + 1 < n) ? " " : "");
    }
    std::printf("\n");
}

int main(int argc, const char *argv[]) {
    @autoreleasepool {
        if (argc < 2) {
            std::fprintf(stderr, "Usage: %s <path-to-audio-file> [bands=8]\n", argv[0]);
            return 1;
        }

        const char *filePath = argv[1];
        uint32_t bands = 8;
        if (argc >= 3) {
            long parsed = std::strtol(argv[2], nullptr, 10);
            if (parsed == 5 || parsed == 8 || parsed == 12) {
                bands = (uint32_t)parsed;
            } else {
                std::fprintf(stderr, "[WARN] Unsupported band count '%s', defaulting to 8\n", argv[2]);
            }
        }

        bool allPassed = true;

        NSString *nsPath = [NSString stringWithUTF8String:filePath];
        NSURL *fileURL = [NSURL fileURLWithPath:nsPath];
        ExtAudioFileRef extFile = nullptr;
        OSStatus status = ExtAudioFileOpenURL((__bridge CFURLRef)fileURL, &extFile);
        CheckStatus(status, "ExtAudioFileOpenURL", allPassed);
        if (status != noErr || !extFile) {
            return 1;
        }

        AudioStreamBasicDescription fileFormat;
        std::memset(&fileFormat, 0, sizeof(fileFormat));
        UInt32 propSize = sizeof(fileFormat);
        status = ExtAudioFileGetProperty(extFile, kExtAudioFileProperty_FileDataFormat, &propSize, &fileFormat);
        CheckStatus(status, "Read file format", allPassed);

        const Float64 sampleRate = (fileFormat.mSampleRate > 0.0) ? fileFormat.mSampleRate : 44100.0;
        const UInt32 channels = 2;
        const UInt32 sliceFrames = 512;

        AudioStreamBasicDescription clientASBD = MakeNonInterleavedFloatASBD(sampleRate, channels);
        status = ExtAudioFileSetProperty(extFile, kExtAudioFileProperty_ClientDataFormat, sizeof(clientASBD), &clientASBD);
        CheckStatus(status, "Set ExtAudioFile client format (2ch, Float32 non-interleaved)", allPassed);
        if (status != noErr) {
            ExtAudioFileDispose(extFile);
            return 1;
        }

        AudioComponentDescription desc;
        std::memset(&desc, 0, sizeof(desc));
        desc.componentType = 'aufx';
        desc.componentSubType = 'KTVZ';
        desc.componentManufacturer = 'RWAV';

        AudioComponent comp = AudioComponentFindNext(nullptr, &desc);
        if (!comp) {
            std::fprintf(stderr, "[FAIL] Could not find AudioComponent 'aufx' 'KTVZ' 'RWAV'\n");
            ExtAudioFileDispose(extFile);
            return 1;
        }
        std::printf("[PASS] Found AudioComponent 'aufx' 'KTVZ' 'RWAV'\n");

        AudioComponentInstance au = nullptr;
        status = AudioComponentInstanceNew(comp, &au);
        CheckStatus(status, "AudioComponentInstanceNew", allPassed);
        if (status != noErr || !au) {
            ExtAudioFileDispose(extFile);
            return 1;
        }

        status = AudioUnitSetProperty(au, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Input, 0, &clientASBD, sizeof(clientASBD));
        CheckStatus(status, "Set AU input StreamFormat", allPassed);

        status = AudioUnitSetProperty(au, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Output, 0, &clientASBD, sizeof(clientASBD));
        CheckStatus(status, "Set AU output StreamFormat", allPassed);

        FileStreamContext fileCtx;
        fileCtx.extFile = extFile;
        fileCtx.channels = channels;

        AURenderCallbackStruct cb;
        std::memset(&cb, 0, sizeof(cb));
        cb.inputProc = FileRenderCallback;
        cb.inputProcRefCon = &fileCtx;

        status = AudioUnitSetProperty(au, kAudioUnitProperty_SetRenderCallback, kAudioUnitScope_Input, 0, &cb, sizeof(cb));
        CheckStatus(status, "Set file render callback", allPassed);

        status = AudioUnitInitialize(au);
        CheckStatus(status, "AudioUnitInitialize", allPassed);

        AuAnalyzerHandle *probe = kitt_au_create((float)sampleRate, bands);
        if (!probe) {
            std::fprintf(stderr, "[FAIL] kitt_au_create returned null\n");
            allPassed = false;
        }

        std::vector<float> outL(sliceFrames, 0.0f);
        std::vector<float> outR(sliceFrames, 0.0f);
        UInt32 ablSize = (UInt32)(offsetof(AudioBufferList, mBuffers) + sizeof(AudioBuffer) * channels);
        std::vector<uint8_t> ablStorage(ablSize, 0);
        AudioBufferList *ioData = reinterpret_cast<AudioBufferList *>(ablStorage.data());

        // Stream up to ~15 seconds of audio in 512-frame slices and log meters roughly every ~0.5s
        const UInt64 maxTotalFrames = (UInt64)(sampleRate * 15.0);
        const UInt32 slicesPerReport = std::max<UInt32>(1, (UInt32)std::llround((sampleRate * 0.5) / sliceFrames));

        UInt64 renderedFrames = 0;
        UInt32 sliceIndex = 0;
        UInt32 slicesSinceReport = 0;
        int reportIndex = 0;
        double maxAbsL = 0.0;
        double maxAbsR = 0.0;
        size_t nonZeroL = 0;
        size_t nonZeroR = 0;

        std::printf("Streaming '%s' (rate=%.0f Hz, bands=%u)...\n", filePath, sampleRate, bands);

        while (renderedFrames < maxTotalFrames && !fileCtx.eofReached) {
            std::fill(outL.begin(), outL.end(), 0.0f);
            std::fill(outR.begin(), outR.end(), 0.0f);

            ioData->mNumberBuffers = channels;
            ioData->mBuffers[0].mNumberChannels = 1;
            ioData->mBuffers[0].mDataByteSize = sliceFrames * (UInt32)sizeof(float);
            ioData->mBuffers[0].mData = outL.data();

            ioData->mBuffers[1].mNumberChannels = 1;
            ioData->mBuffers[1].mDataByteSize = sliceFrames * (UInt32)sizeof(float);
            ioData->mBuffers[1].mData = outR.data();

            AudioUnitRenderActionFlags flags = 0;
            AudioTimeStamp ts;
            std::memset(&ts, 0, sizeof(ts));
            ts.mSampleTime = (Float64)renderedFrames;
            ts.mFlags = kAudioTimeStampSampleTimeValid;

            status = AudioUnitRender(au, &flags, &ts, 0, sliceFrames, ioData);
            if (status != noErr) {
                std::fprintf(stderr, "[FAIL] AudioUnitRender at slice %u: OSStatus = %d\n", sliceIndex, (int)status);
                allPassed = false;
                break;
            }

            if (probe) {
                kitt_au_process_stereo(probe, outL.data(), outR.data(), sliceFrames);
            }

            for (UInt32 i = 0; i < sliceFrames; i++) {
                double aL = std::fabs((double)outL[i]);
                double aR = std::fabs((double)outR[i]);
                if (!std::isfinite(aL) || !std::isfinite(aR)) {
                    std::fprintf(stderr, "[FAIL] Non-finite sample at slice %u\n", sliceIndex);
                    allPassed = false;
                }
                if (aL > maxAbsL) maxAbsL = aL;
                if (aR > maxAbsR) maxAbsR = aR;
                if (aL > 0.0) nonZeroL++;
                if (aR > 0.0) nonZeroR++;
            }

            renderedFrames += sliceFrames;
            sliceIndex += 1;
            slicesSinceReport += 1;

            if (probe && (slicesSinceReport >= slicesPerReport || fileCtx.eofReached)) {
                double secStart = (double)(renderedFrames - slicesSinceReport * sliceFrames) / sampleRate;
                double secEnd = (double)renderedFrames / sampleRate;
                PrintMeterRow(reportIndex++, secStart, secEnd, probe, bands, allPassed);
                slicesSinceReport = 0;
            }
        }

        std::printf("File render summary: slices=%u, frames=%llu (%.2fs), eof=%s\n",
                    sliceIndex,
                    (unsigned long long)renderedFrames,
                    (double)renderedFrames / sampleRate,
                    fileCtx.eofReached ? "yes" : "no");
        std::printf("Output peak L=%.6f (non-zero=%zu), peak R=%.6f (non-zero=%zu)\n",
                    maxAbsL, nonZeroL, maxAbsR, nonZeroR);
        std::printf("Callback pull count=%u, frames pulled=%llu\n",
                    fileCtx.pullCount, (unsigned long long)fileCtx.totalFramesPulled);

        if (probe) {
            kitt_au_destroy(probe);
        }
        AudioUnitUninitialize(au);
        AudioComponentInstanceDispose(au);
        ExtAudioFileDispose(extFile);
        return allPassed ? 0 : 1;
    }
}