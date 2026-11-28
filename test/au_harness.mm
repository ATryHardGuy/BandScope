// Build & run from retrowave root:
// clang++ -std=c++17 -O2 -Iau-wrapper -framework CoreAudio -framework AudioToolbox -framework Foundation test/au_harness.mm -o test/au_harness
// ./test/au_harness

#import <AudioToolbox/AudioToolbox.h>
#import <Foundation/Foundation.h>
#include "KittAuBridge.h"
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <vector>

struct TestToneContext {
    double sampleRate = 44100.0;
    double phaseLeft = 0.0;
    double phaseRight = 0.0;
    double freqLeft = 440.0;
    double freqRight = 880.0;
    float amplitude = 0.25f;
    bool silent = false;
    UInt32 pullCount = 0;
    UInt64 totalFramesPulled = 0;
};

static OSStatus ToneRenderCallback(void *inRefCon,
                                   AudioUnitRenderActionFlags *ioActionFlags,
                                   const AudioTimeStamp *inTimeStamp,
                                   UInt32 inBusNumber,
                                   UInt32 inNumberFrames,
                                   AudioBufferList *ioData) {
    (void)ioActionFlags;
    (void)inTimeStamp;
    (void)inBusNumber;

    TestToneContext *ctx = static_cast<TestToneContext *>(inRefCon);
    if (!ctx || !ioData) {
        return kAudioUnitErr_InvalidPropertyValue;
    }

    const double twoPi = 2.0 * M_PI;
    for (UInt32 bufIdx = 0; bufIdx < ioData->mNumberBuffers; bufIdx++) {
        AudioBuffer *buf = &ioData->mBuffers[bufIdx];
        if (!buf->mData) {
            continue;
        }
        UInt32 maxFrames = buf->mDataByteSize / (UInt32)sizeof(float);
        UInt32 frames = (inNumberFrames < maxFrames) ? inNumberFrames : maxFrames;
        float *samples = static_cast<float *>(buf->mData);

        if (ctx->silent) {
            std::memset(samples, 0, frames * sizeof(float));
        } else {
            double freq = (bufIdx == 0) ? ctx->freqLeft : ctx->freqRight;
            double &phase = (bufIdx == 0) ? ctx->phaseLeft : ctx->phaseRight;
            double step = (twoPi * freq) / ctx->sampleRate;

            for (UInt32 i = 0; i < frames; i++) {
                samples[i] = (float)(ctx->amplitude * std::sin(phase));
                phase += step;
                if (phase >= twoPi) {
                    phase -= twoPi;
                }
            }
        }
        buf->mDataByteSize = frames * (UInt32)sizeof(float);
    }

    ctx->pullCount += 1;
    ctx->totalFramesPulled += inNumberFrames;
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

static void PrintMeterSnapshot(const char *label,
                             AuAnalyzerHandle *probe,
                             size_t maxBands,
                             bool &allPassed) {
    std::vector<float> levels(maxBands, 0.0f);
    std::vector<float> peaks(maxBands, 0.0f);
    size_t count = kitt_au_read_norm_meters(probe, levels.data(), peaks.data(), maxBands);
    size_t clamped = (count < maxBands) ? count : maxBands;

    bool allFinite = true;
    float maxLevel = 0.0f;
    float maxPeak = 0.0f;

    std::printf("  [%s] bands_read=%zu (max=%zu): ", label, count, maxBands);
    for (size_t i = 0; i < clamped; i++) {
        if (!std::isfinite(levels[i]) || !std::isfinite(peaks[i])) {
            allFinite = false;
        }
        if (levels[i] > maxLevel) maxLevel = levels[i];
        if (peaks[i] > maxPeak) maxPeak = peaks[i];
        std::printf("b%zu=%.3f(p=%.3f)%s", i, levels[i], peaks[i], (i + 1 < clamped) ? " " : "");
    }
    std::printf("\n");

    if (!allFinite) {
        std::fprintf(stderr, "[FAIL] Non-finite meter values in [%s]\n", label);
        allPassed = false;
    }
}

int main() {
    @autoreleasepool {
        bool allPassed = true;

        AudioComponentDescription desc;
        std::memset(&desc, 0, sizeof(desc));
        desc.componentType = 'aufx';
        desc.componentSubType = 'KTVZ';
        desc.componentManufacturer = 'RWAV';

        AudioComponent comp = AudioComponentFindNext(nullptr, &desc);
        if (!comp) {
            std::fprintf(stderr, "[FAIL] Could not find AudioComponent 'aufx' 'KTVZ' 'RWAV'\n");
            return 1;
        }
        std::printf("[PASS] Found AudioComponent 'aufx' 'KTVZ' 'RWAV'\n");

        AudioComponentInstance au = nullptr;
        OSStatus status = AudioComponentInstanceNew(comp, &au);
        CheckStatus(status, "AudioComponentInstanceNew", allPassed);
        if (status != noErr || !au) {
            return 1;
        }

        const Float64 sampleRate = 44100.0;
        const UInt32 channels = 2;
        const UInt32 sliceFrames = 128;

        AudioStreamBasicDescription asbd = MakeNonInterleavedFloatASBD(sampleRate, channels);
        status = AudioUnitSetProperty(au, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Input, 0, &asbd, sizeof(asbd));
        CheckStatus(status, "Set input StreamFormat (2ch, 44100Hz, Float32 non-interleaved)", allPassed);

        status = AudioUnitSetProperty(au, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Output, 0, &asbd, sizeof(asbd));
        CheckStatus(status, "Set output StreamFormat (2ch, 44100Hz, Float32 non-interleaved)", allPassed);

        TestToneContext toneCtx;
        toneCtx.sampleRate = sampleRate;

        AURenderCallbackStruct cb;
        std::memset(&cb, 0, sizeof(cb));
        cb.inputProc = ToneRenderCallback;
        cb.inputProcRefCon = &toneCtx;

        status = AudioUnitSetProperty(au, kAudioUnitProperty_SetRenderCallback, kAudioUnitScope_Input, 0, &cb, sizeof(cb));
        CheckStatus(status, "Set input render callback (440Hz L / 880Hz R)", allPassed);

        status = AudioUnitInitialize(au);
        CheckStatus(status, "AudioUnitInitialize", allPassed);

        // Standalone analyzer check to verify band response, silence decay, and band count switching
        AuAnalyzerHandle *probe = kitt_au_create((float)sampleRate, 8);
        if (!probe) {
            std::fprintf(stderr, "[FAIL] kitt_au_create returned null\n");
            allPassed = false;
        } else {
            const UInt32 probeFrames = 512;
            std::vector<float> testL(probeFrames, 0.0f);
            std::vector<float> testR(probeFrames, 0.0f);
            const double twoPi = 2.0 * M_PI;
            double pL = 0.0, pR = 0.0;

            for (UInt32 i = 0; i < probeFrames; i++) {
                testL[i] = (float)(0.25 * std::sin(pL));
                testR[i] = (float)(0.25 * std::sin(pR));
                pL += (twoPi * 440.0) / sampleRate;
                pR += (twoPi * 880.0) / sampleRate;
            }
            for (int b = 0; b < 20; b++) {
                kitt_au_process_stereo(probe, testL.data(), testR.data(), probeFrames);
            }
            PrintMeterSnapshot("8-band active tone", probe, 8, allPassed);

            std::fill(testL.begin(), testL.end(), 0.0f);
            std::fill(testR.begin(), testR.end(), 0.0f);
            for (int b = 0; b < 40; b++) {
                kitt_au_process_stereo(probe, testL.data(), testR.data(), probeFrames);
            }
            PrintMeterSnapshot("8-band after silence", probe, 8, allPassed);

            kitt_au_configure(probe, (float)sampleRate, 5);
            pL = 0.0; pR = 0.0;
            for (UInt32 i = 0; i < probeFrames; i++) {
                testL[i] = (float)(0.40 * std::sin(pL));
                testR[i] = (float)(0.40 * std::sin(pR));
                pL += (twoPi * 220.0) / sampleRate;
                pR += (twoPi * 660.0) / sampleRate;
            }
            for (int b = 0; b < 20; b++) {
                kitt_au_process_stereo(probe, testL.data(), testR.data(), probeFrames);
            }
            PrintMeterSnapshot("5-band louder tone", probe, 5, allPassed);

            kitt_au_destroy(probe);
        }

        // Render loop through installed AU component (~0.5s of 128-frame slices = 173 slices)
        const int numSlices = 173;
        std::vector<float> outL(sliceFrames, 0.0f);
        std::vector<float> outR(sliceFrames, 0.0f);

        UInt32 ablSize = (UInt32)(offsetof(AudioBufferList, mBuffers) + sizeof(AudioBuffer) * channels);
        std::vector<uint8_t> ablStorage(ablSize, 0);
        AudioBufferList *ioData = reinterpret_cast<AudioBufferList *>(ablStorage.data());

        double maxAbsL = 0.0;
        double maxAbsR = 0.0;
        size_t nonZeroL = 0;
        size_t nonZeroR = 0;

        for (int s = 0; s < numSlices; s++) {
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
            ts.mSampleTime = (Float64)(s * sliceFrames);
            ts.mFlags = kAudioTimeStampSampleTimeValid;

            status = AudioUnitRender(au, &flags, &ts, 0, sliceFrames, ioData);
            if (status != noErr) {
                std::fprintf(stderr, "[FAIL] AudioUnitRender on slice %d: OSStatus = %d\n", s, (int)status);
                allPassed = false;
                break;
            }

            for (UInt32 i = 0; i < sliceFrames; i++) {
                double aL = std::fabs((double)outL[i]);
                double aR = std::fabs((double)outR[i]);
                if (!std::isfinite(aL) || !std::isfinite(aR)) {
                    std::fprintf(stderr, "[FAIL] Non-finite output sample on slice %d\n", s);
                    allPassed = false;
                }
                if (aL > maxAbsL) maxAbsL = aL;
                if (aR > maxAbsR) maxAbsR = aR;
                if (aL > 0.0) nonZeroL++;
                if (aR > 0.0) nonZeroR++;
            }
        }

        std::printf("Render summary: slices=%d, frames_per_slice=%u, total_frames=%llu\n",
                    numSlices, sliceFrames, (unsigned long long)(numSlices * sliceFrames));
        std::printf("Output peak L=%.6f (non-zero=%zu), peak R=%.6f (non-zero=%zu)\n",
                    maxAbsL, nonZeroL, maxAbsR, nonZeroR);
        std::printf("Callback pull count=%u, frames pulled=%llu\n",
                    toneCtx.pullCount, (unsigned long long)toneCtx.totalFramesPulled);

        AudioUnitUninitialize(au);
        AudioComponentInstanceDispose(au);
        return allPassed ? 0 : 1;
    }
}