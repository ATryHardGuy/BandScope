#import "KittVisualizerAU.h"
#import "KittAuBridge.h"
#import <AVFoundation/AVFoundation.h>
#import <CoreFoundation/CoreFoundation.h>
#include <algorithm>
#include <atomic>
#include <cmath>
#include <cstring>
#include <vector>

static const AUParameterAddress kParamBandCount = 0;

@implementation KittVisualizerAU {
    AVAudioPCMBuffer *_pcmBuffer;
    AUAudioUnitBus *_inputBus;
    AUAudioUnitBus *_outputBus;
    AUAudioUnitBusArray *_inputBusArray;
    AUAudioUnitBusArray *_outputBusArray;
    AUParameterTree *_paramTree;

    AuAnalyzerHandle *_analyzer;
    double _sampleRate;
    std::atomic<uint32_t> _desiredBands;
    uint32_t _activeBands;
}

- (instancetype)initWithComponentDescription:(AudioComponentDescription)componentDescription
                                     options:(AudioComponentInstantiationOptions)options
                                       error:(NSError **)outError {
    self = [super initWithComponentDescription:componentDescription options:options error:outError];
    if (!self) {
        return nil;
    }

    _sampleRate = 44100.0;
    _desiredBands.store(8, std::memory_order_relaxed);
    _activeBands = 8;
    _analyzer = kitt_au_create((float)_sampleRate, _activeBands);

    AVAudioFormat *defaultFormat = [[AVAudioFormat alloc] initStandardFormatWithSampleRate:_sampleRate channels:2];
    _inputBus = [[AUAudioUnitBus alloc] initWithFormat:defaultFormat error:outError];
    _outputBus = [[AUAudioUnitBus alloc] initWithFormat:defaultFormat error:outError];
    if (!_inputBus || !_outputBus) {
        return nil;
    }
    _inputBus.maximumChannelCount = 2;
    _outputBus.maximumChannelCount = 2;

    _inputBusArray = [[AUAudioUnitBusArray alloc] initWithAudioUnit:self
                                                    busType:AUAudioUnitBusTypeInput
                                                     busses:@[_inputBus]];
    _outputBusArray = [[AUAudioUnitBusArray alloc] initWithAudioUnit:self
                                                     busType:AUAudioUnitBusTypeOutput
                                                      busses:@[_outputBus]];

    AUParameter *bandParam = [AUParameterTree createParameterWithIdentifier:@"bands"
                                                                     name:@"Bands (5/8/12)"
                                                                  address:kParamBandCount
                                                                      min:5
                                                                      max:12
                                                                     unit:kAudioUnitParameterUnit_Indexed
                                                                 unitName:nil
                                                                    flags:kAudioUnitParameterFlag_IsReadable |
                                                                          kAudioUnitParameterFlag_IsWritable
                                                             valueStrings:@[@"5", @"8", @"12"]
                                                      dependentParameters:nil];
    bandParam.value = 8.0f;
    _paramTree = [AUParameterTree createTreeWithChildren:@[bandParam]];

    __weak KittVisualizerAU *weakSelf = self;
    _paramTree.implementorValueProvider = ^AUValue(AUParameter *param) {
        KittVisualizerAU *strongSelf = weakSelf;
        if (!strongSelf) return 8.0f;
        if (param.address == kParamBandCount) {
            return (AUValue)strongSelf->_desiredBands.load(std::memory_order_relaxed);
        }
        return param.value;
    };

    _paramTree.implementorValueObserver = ^(AUParameter *param, AUValue value) {
        KittVisualizerAU *strongSelf = weakSelf;
        if (!strongSelf) return;
        if (param.address == kParamBandCount) {
            uint32_t b = (uint32_t)std::lround(value);
            if (b != 5 && b != 8 && b != 12) {
                b = 8;
            }
            strongSelf->_desiredBands.store(b, std::memory_order_relaxed);
        }
    };

    self.maximumFramesToRender = 4096;
    return self;
}

- (void)dealloc {
    if (_analyzer != nullptr) {
        kitt_au_destroy(_analyzer);
        _analyzer = nullptr;
    }
}

- (uint32_t)bandCount {
    return _desiredBands.load(std::memory_order_relaxed);
}

- (void)setBandCount:(uint32_t)bandCount {
    uint32_t b = (bandCount == 5 || bandCount == 8 || bandCount == 12) ? bandCount : 8;
    _desiredBands.store(b, std::memory_order_relaxed);
}

- (AUAudioUnitBusArray *)inputBusses {
    return _inputBusArray;
}

- (AUAudioUnitBusArray *)outputBusses {
    return _outputBusArray;
}

- (AUParameterTree *)parameterTree {
    return _paramTree;
}

- (BOOL)allocateRenderResourcesAndReturnError:(NSError **)outError {
    if (![super allocateRenderResourcesAndReturnError:outError]) {
        return NO;
    }

    _sampleRate = _outputBus.format.sampleRate > 0.0 ? _outputBus.format.sampleRate : 44100.0;
    uint32_t b = _desiredBands.load(std::memory_order_relaxed);
    _activeBands = b;

    if (_analyzer == nullptr) {
        _analyzer = kitt_au_create((float)_sampleRate, _activeBands);
    } else {
        kitt_au_configure(_analyzer, (float)_sampleRate, _activeBands);
    }

    AVAudioFormat *renderFormat = [[AVAudioFormat alloc] initStandardFormatWithSampleRate:_sampleRate
                                                                                channels:std::max<AVAudioChannelCount>(1, _outputBus.format.channelCount)];
    _pcmBuffer = [[AVAudioPCMBuffer alloc] initWithPCMFormat:renderFormat frameCapacity:self.maximumFramesToRender];
    return _pcmBuffer != nil;
}

- (void)deallocateRenderResources {
    _pcmBuffer = nil;
    [super deallocateRenderResources];
}

- (void)processStereoLeft:(const float *)leftIn
                    right:(const float *)rightIn
               frameCount:(size_t)frameCount {
    if (_analyzer == nullptr || leftIn == nullptr || frameCount == 0) {
        return;
    }
    uint32_t targetBands = _desiredBands.load(std::memory_order_relaxed);
    if (targetBands != _activeBands) {
        _activeBands = targetBands;
        kitt_au_configure(_analyzer, (float)_sampleRate, _activeBands);
    }
    kitt_au_process_stereo(_analyzer, leftIn, rightIn, frameCount);
}

- (AUInternalRenderBlock)internalRenderBlock {
    __weak KittVisualizerAU *weakSelf = self;
    __block AuAnalyzerHandle *analyzer = _analyzer;
    __block std::atomic<uint32_t> *desiredBandsPtr = &_desiredBands;
    __block uint32_t activeBands = _activeBands;
    __block float sampleRate = (float)_sampleRate;
    __block AVAudioPCMBuffer *pcmBuffer = _pcmBuffer;

    return ^AUAudioUnitStatus(AudioUnitRenderActionFlags *actionFlags,
                              const AudioTimeStamp *timestamp,
                              AUAudioFrameCount frameCount,
                              NSInteger outputBusNumber,
                              AudioBufferList *outputData,
                              const AURenderEvent *realtimeEventListHead,
                              AURenderPullInputBlock pullInputBlock) {
        (void)actionFlags;
        (void)outputBusNumber;
        (void)realtimeEventListHead;
        (void)weakSelf;

        if (pullInputBlock == nil || outputData == nullptr || outputData->mNumberBuffers == 0) {
            return kAudioUnitErr_NoConnection;
        }

        if (pcmBuffer == nil || frameCount > pcmBuffer.frameCapacity) {
            return kAudioUnitErr_TooManyFramesToProcess;
        }

        AudioUnitRenderActionFlags pullFlags = 0;
        AudioBufferList *inABL = pcmBuffer.mutableAudioBufferList;
        for (UInt32 i = 0; i < inABL->mNumberBuffers && i < outputData->mNumberBuffers; i++) {
            inABL->mBuffers[i].mDataByteSize = frameCount * sizeof(float);
        }

        AUAudioUnitStatus pullStatus = pullInputBlock(&pullFlags, timestamp, frameCount, 0, inABL);
        if (pullStatus != noErr) {
            return pullStatus;
        }

        uint32_t targetBands = desiredBandsPtr->load(std::memory_order_relaxed);
        if (targetBands != activeBands) {
            activeBands = targetBands;
            if (analyzer != nullptr) {
                kitt_au_configure(analyzer, sampleRate, activeBands);
            }
        }

        const float *leftIn = nullptr;
        const float *rightIn = nullptr;
        if (inABL->mNumberBuffers >= 1 && inABL->mBuffers[0].mData != nullptr) {
            leftIn = static_cast<const float *>(inABL->mBuffers[0].mData);
        }
        if (inABL->mNumberBuffers >= 2 && inABL->mBuffers[1].mData != nullptr) {
            rightIn = static_cast<const float *>(inABL->mBuffers[1].mData);
        }

        if (analyzer != nullptr && leftIn != nullptr) {
            kitt_au_process_stereo(analyzer, leftIn, rightIn, (size_t)frameCount);
        }

        for (UInt32 outIdx = 0; outIdx < outputData->mNumberBuffers; outIdx++) {
            AudioBuffer *outBuf = &outputData->mBuffers[outIdx];
            if (outBuf->mData == nullptr) {
                continue;
            }
            outBuf->mDataByteSize = frameCount * sizeof(float);
            if (outIdx < inABL->mNumberBuffers && inABL->mBuffers[outIdx].mData != nullptr) {
                std::memcpy(outBuf->mData, inABL->mBuffers[outIdx].mData, frameCount * sizeof(float));
            } else if (leftIn != nullptr) {
                std::memcpy(outBuf->mData, leftIn, frameCount * sizeof(float));
            } else {
                std::memset(outBuf->mData, 0, frameCount * sizeof(float));
            }
        }

        return noErr;
    };
}

@end

#ifdef __cplusplus
extern "C" {
#endif

typedef struct KittPropertyListenerRecord {
    AudioUnitPropertyID propID;
    AudioUnitPropertyListenerProc proc;
    void *refCon;
} KittPropertyListenerRecord;

typedef struct KittPlugInInstance {
    AudioComponentPlugInInterface interface;
    AudioComponentInstance instance;
    KittVisualizerAU *au;
    AUInternalRenderBlock renderBlock;
    BOOL initialized;
    Float64 sampleRate;
    UInt32 inputChannels;
    UInt32 outputChannels;
    AURenderCallback inputCallback;
    void *inputCallbackRefCon;
    AudioUnitConnection inputConnection;
    BOOL hasInputConnection;
    std::vector<KittPropertyListenerRecord> listeners;
    std::vector<std::vector<float>> scratchBuffers;
} KittPlugInInstance;

static KittPlugInInstance *KittGetPlugIn(void *inSelf) {
    if (inSelf == nullptr) {
        return nullptr;
    }
    return static_cast<KittPlugInInstance *>(inSelf);
}

static void KittEnsureScratchBuffers(KittPlugInInstance *plugIn, UInt32 numBuffers, UInt32 numFrames) {
    if (!plugIn) {
        return;
    }
    if (plugIn->scratchBuffers.size() < numBuffers) {
        plugIn->scratchBuffers.resize(numBuffers);
    }
    for (UInt32 i = 0; i < numBuffers; i++) {
        if (plugIn->scratchBuffers[i].size() < numFrames) {
            plugIn->scratchBuffers[i].resize(numFrames, 0.0f);
        }
    }
}

static void KittNotifyPropertyListeners(KittPlugInInstance *plugIn,
                                      AudioUnitPropertyID propID,
                                      AudioUnitScope scope,
                                      AudioUnitElement element) {
    if (!plugIn) {
        return;
    }
    std::vector<KittPropertyListenerRecord> copy = plugIn->listeners;
    for (const auto &rec : copy) {
        if (rec.propID == propID && rec.proc != nullptr) {
            rec.proc(rec.refCon, plugIn->instance, propID, scope, element);
        }
    }
}

static bool KittIsSupportedChannelPair(UInt32 inCh, UInt32 outCh) {
    return (inCh == 1 && outCh == 1) || (inCh == 2 && outCh == 2);
}

static AudioStreamBasicDescription KittMakeASBD(Float64 sampleRate, UInt32 channels) {
    AudioStreamBasicDescription asbd = {0};
    UInt32 ch = (channels == 0) ? 2 : channels;
    asbd.mSampleRate = (sampleRate > 0.0) ? sampleRate : 44100.0;
    asbd.mFormatID = kAudioFormatLinearPCM;
    asbd.mFormatFlags = kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked | kAudioFormatFlagIsNonInterleaved;
    asbd.mBytesPerPacket = sizeof(float);
    asbd.mFramesPerPacket = 1;
    asbd.mBytesPerFrame = sizeof(float);
    asbd.mChannelsPerFrame = ch;
    asbd.mBitsPerChannel = 32;
    return asbd;
}

static OSStatus KittAU_Initialize(void *inSelf) {
    KittPlugInInstance *plugIn = KittGetPlugIn(inSelf);
    if (!plugIn || !plugIn->au) {
        return kAudioUnitErr_FailedInitialization;
    }
    if (!KittIsSupportedChannelPair(plugIn->inputChannels, plugIn->outputChannels)) {
        return kAudioUnitErr_FormatNotSupported;
    }
    if (plugIn->initialized) {
        return noErr;
    }
    NSError *err = nil;
    if (![plugIn->au allocateRenderResourcesAndReturnError:&err]) {
        return err ? (OSStatus)err.code : kAudioUnitErr_FailedInitialization;
    }
    UInt32 maxFrames = std::max<UInt32>(1, (UInt32)plugIn->au.maximumFramesToRender);
    UInt32 chCount = std::max<UInt32>(1, plugIn->outputChannels);
    KittEnsureScratchBuffers(plugIn, chCount, maxFrames);
    plugIn->renderBlock = [plugIn->au internalRenderBlock];
    plugIn->initialized = YES;
    return noErr;
}

static OSStatus KittAU_Uninitialize(void *inSelf) {
    KittPlugInInstance *plugIn = KittGetPlugIn(inSelf);
    if (!plugIn || !plugIn->au) {
        return kAudioUnitErr_FailedInitialization;
    }
    plugIn->renderBlock = nil;
    [plugIn->au deallocateRenderResources];
    plugIn->initialized = NO;
    return noErr;
}

static OSStatus KittAU_Reset(void *inSelf, AudioUnitScope inScope, AudioUnitElement inElement) {
    KittPlugInInstance *plugIn = KittGetPlugIn(inSelf);
    (void)inScope;
    (void)inElement;
    if (!plugIn || !plugIn->au) {
        return kAudioUnitErr_FailedInitialization;
    }
    if (plugIn->initialized) {
        [plugIn->au deallocateRenderResources];
        NSError *err = nil;
        if (![plugIn->au allocateRenderResourcesAndReturnError:&err]) {
            plugIn->renderBlock = nil;
            plugIn->initialized = NO;
            return err ? (OSStatus)err.code : kAudioUnitErr_FailedInitialization;
        }
        plugIn->renderBlock = [plugIn->au internalRenderBlock];
    }
    return noErr;
}

static OSStatus KittAU_AddPropertyListener(void *inSelf,
                                           AudioUnitPropertyID inID,
                                           AudioUnitPropertyListenerProc inProc,
                                           void *inProcRefCon) {
    KittPlugInInstance *plugIn = KittGetPlugIn(inSelf);
    if (!plugIn || !inProc) {
        return kAudioUnitErr_InvalidPropertyValue;
    }
    plugIn->listeners.push_back({inID, inProc, inProcRefCon});
    return noErr;
}

static OSStatus KittAU_RemovePropertyListener(void *inSelf,
                                              AudioUnitPropertyID inID,
                                              AudioUnitPropertyListenerProc inProc) {
    KittPlugInInstance *plugIn = KittGetPlugIn(inSelf);
    if (!plugIn || !inProc) {
        return kAudioUnitErr_InvalidPropertyValue;
    }
    plugIn->listeners.erase(
        std::remove_if(plugIn->listeners.begin(), plugIn->listeners.end(),
                       [&](const KittPropertyListenerRecord &rec) {
                           return rec.propID == inID && rec.proc == inProc;
                       }),
        plugIn->listeners.end());
    return noErr;
}

static OSStatus KittAU_RemovePropertyListenerWithUserData(void *inSelf,
                                                          AudioUnitPropertyID inID,
                                                          AudioUnitPropertyListenerProc inProc,
                                                          void *inProcRefCon) {
    KittPlugInInstance *plugIn = KittGetPlugIn(inSelf);
    if (!plugIn || !inProc) {
        return kAudioUnitErr_InvalidPropertyValue;
    }
    plugIn->listeners.erase(
        std::remove_if(plugIn->listeners.begin(), plugIn->listeners.end(),
                       [&](const KittPropertyListenerRecord &rec) {
                           return rec.propID == inID && rec.proc == inProc && rec.refCon == inProcRefCon;
                       }),
        plugIn->listeners.end());
    return noErr;
}

static OSStatus KittAU_GetPropertyInfo(void *inSelf,
                                     AudioUnitPropertyID inID,
                                     AudioUnitScope inScope,
                                     AudioUnitElement inElement,
                                     UInt32 *outDataSize,
                                     Boolean *outWritable) {
    (void)inSelf;
    (void)inScope;
    (void)inElement;

    switch (inID) {
        case kAudioUnitProperty_ElementCount:
            if (outDataSize) *outDataSize = sizeof(UInt32);
            if (outWritable) *outWritable = false;
            return noErr;
        case kAudioUnitProperty_StreamFormat:
            if (outDataSize) *outDataSize = sizeof(AudioStreamBasicDescription);
            if (outWritable) *outWritable = true;
            return noErr;
        case kAudioUnitProperty_MaximumFramesPerSlice:
            if (outDataSize) *outDataSize = sizeof(UInt32);
            if (outWritable) *outWritable = true;
            return noErr;
        case kAudioUnitProperty_SetRenderCallback:
            if (outDataSize) *outDataSize = sizeof(AURenderCallbackStruct);
            if (outWritable) *outWritable = true;
            return noErr;
        case kAudioUnitProperty_MakeConnection:
            if (outDataSize) *outDataSize = sizeof(AudioUnitConnection);
            if (outWritable) *outWritable = true;
            return noErr;
        case kAudioUnitProperty_PresentPreset:
            if (outDataSize) *outDataSize = sizeof(AUPreset);
            if (outWritable) *outWritable = true;
            return noErr;
        case kAudioUnitProperty_ClassInfo:
            if (outDataSize) *outDataSize = sizeof(CFPropertyListRef);
            if (outWritable) *outWritable = true;
            return noErr;
        case kAudioUnitProperty_SupportedNumChannels:
            if (outDataSize) *outDataSize = sizeof(AUChannelInfo) * 2;
            if (outWritable) *outWritable = false;
            return noErr;
        default:
            return kAudioUnitErr_InvalidProperty;
    }
}

static OSStatus KittAU_GetProperty(void *inSelf,
                                 AudioUnitPropertyID inID,
                                 AudioUnitScope inScope,
                                 AudioUnitElement inElement,
                                 void *outData,
                                 UInt32 *ioDataSize) {
    KittPlugInInstance *plugIn = KittGetPlugIn(inSelf);
    (void)inElement;
    if (!plugIn || !plugIn->au || !outData || !ioDataSize) {
        return kAudioUnitErr_InvalidPropertyValue;
    }

    switch (inID) {
        case kAudioUnitProperty_ElementCount: {
            if (*ioDataSize < sizeof(UInt32)) {
                return kAudioUnitErr_InvalidPropertyValue;
            }
            UInt32 count = 1;
            std::memcpy(outData, &count, sizeof(count));
            *ioDataSize = sizeof(count);
            return noErr;
        }
        case kAudioUnitProperty_StreamFormat: {
            if (*ioDataSize < sizeof(AudioStreamBasicDescription)) {
                return kAudioUnitErr_InvalidPropertyValue;
            }
            UInt32 ch = (inScope == kAudioUnitScope_Input) ? plugIn->inputChannels : plugIn->outputChannels;
            AudioStreamBasicDescription asbd = KittMakeASBD(plugIn->sampleRate, ch);
            std::memcpy(outData, &asbd, sizeof(asbd));
            *ioDataSize = sizeof(asbd);
            return noErr;
        }
        case kAudioUnitProperty_MaximumFramesPerSlice: {
            if (*ioDataSize < sizeof(UInt32)) {
                return kAudioUnitErr_InvalidPropertyValue;
            }
            UInt32 maxFrames = (UInt32)plugIn->au.maximumFramesToRender;
            std::memcpy(outData, &maxFrames, sizeof(maxFrames));
            *ioDataSize = sizeof(maxFrames);
            return noErr;
        }
        case kAudioUnitProperty_MakeConnection: {
            if (!plugIn->hasInputConnection) {
                return kAudioUnitErr_NoConnection;
            }
            if (*ioDataSize < sizeof(AudioUnitConnection)) {
                return kAudioUnitErr_InvalidPropertyValue;
            }
            std::memcpy(outData, &plugIn->inputConnection, sizeof(AudioUnitConnection));
            *ioDataSize = sizeof(AudioUnitConnection);
            return noErr;
        }
        case kAudioUnitProperty_PresentPreset: {
            if (*ioDataSize < sizeof(AUPreset)) {
                return kAudioUnitErr_InvalidPropertyValue;
            }
            AUPreset preset = {0};
            preset.presetNumber = 0;
            preset.presetName = CFSTR("Default");
            std::memcpy(outData, &preset, sizeof(preset));
            *ioDataSize = sizeof(preset);
            return noErr;
        }
        case kAudioUnitProperty_ClassInfo: {
            if (*ioDataSize < sizeof(CFPropertyListRef)) {
                return kAudioUnitErr_InvalidPropertyValue;
            }
            CFMutableDictionaryRef dict = CFDictionaryCreateMutable(
                kCFAllocatorDefault, 0, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
            SInt32 typeVal = (SInt32)'aufx';
            SInt32 subTypeVal = (SInt32)'KTVZ';
            SInt32 mfgVal = (SInt32)'RWAV';
            SInt32 verVal = 0x00010000;

            CFNumberRef typeNum = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &typeVal);
            CFNumberRef subNum = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &subTypeVal);
            CFNumberRef mfgNum = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &mfgVal);
            CFNumberRef verNum = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &verVal);

            CFDictionarySetValue(dict, CFSTR("type"), typeNum);
            CFDictionarySetValue(dict, CFSTR("subtype"), subNum);
            CFDictionarySetValue(dict, CFSTR("manufacturer"), mfgNum);
            CFDictionarySetValue(dict, CFSTR("version"), verNum);
            CFDictionarySetValue(dict, CFSTR("name"), CFSTR("KITT Visualizer Default"));

            CFRelease(typeNum);
            CFRelease(subNum);
            CFRelease(mfgNum);
            CFRelease(verNum);

            CFPropertyListRef plist = (CFPropertyListRef)dict;
            std::memcpy(outData, &plist, sizeof(plist));
            *ioDataSize = sizeof(plist);
            return noErr;
        }
        case kAudioUnitProperty_SupportedNumChannels: {
            AUChannelInfo info[2];
            info[0].inChannels = 2;
            info[0].outChannels = 2;
            info[1].inChannels = 1;
            info[1].outChannels = 1;
            if (*ioDataSize < sizeof(info)) {
                return kAudioUnitErr_InvalidPropertyValue;
            }
            std::memcpy(outData, info, sizeof(info));
            *ioDataSize = sizeof(info);
            return noErr;
        }
        default:
            return kAudioUnitErr_InvalidProperty;
    }
}

static OSStatus KittAU_SetProperty(void *inSelf,
                                 AudioUnitPropertyID inID,
                                 AudioUnitScope inScope,
                                 AudioUnitElement inElement,
                                 const void *inData,
                                 UInt32 inDataSize) {
    KittPlugInInstance *plugIn = KittGetPlugIn(inSelf);
    if (!plugIn || !plugIn->au || !inData) {
        return kAudioUnitErr_InvalidPropertyValue;
    }

    switch (inID) {
        case kAudioUnitProperty_StreamFormat: {
            if (inDataSize < sizeof(AudioStreamBasicDescription)) {
                return kAudioUnitErr_InvalidPropertyValue;
            }
            const AudioStreamBasicDescription *asbd = static_cast<const AudioStreamBasicDescription *>(inData);
            if (asbd->mFormatID != kAudioFormatLinearPCM ||
                !(asbd->mFormatFlags & kAudioFormatFlagIsFloat)) {
                return kAudioUnitErr_FormatNotSupported;
            }
            if (asbd->mChannelsPerFrame != 1 && asbd->mChannelsPerFrame != 2) {
                return kAudioUnitErr_FormatNotSupported;
            }
            if (asbd->mSampleRate > 0.0) {
                plugIn->sampleRate = asbd->mSampleRate;
            }
            if (inScope == kAudioUnitScope_Input) {
                plugIn->inputChannels = asbd->mChannelsPerFrame;
            } else {
                plugIn->outputChannels = asbd->mChannelsPerFrame;
            }
            KittNotifyPropertyListeners(plugIn, inID, inScope, inElement);
            return noErr;
        }
        case kAudioUnitProperty_MaximumFramesPerSlice: {
            if (inDataSize < sizeof(UInt32)) {
                return kAudioUnitErr_InvalidPropertyValue;
            }
            UInt32 newMax = *(const UInt32 *)inData;
            if (newMax == 0) {
                return kAudioUnitErr_InvalidPropertyValue;
            }
            plugIn->au.maximumFramesToRender = newMax;
            KittNotifyPropertyListeners(plugIn, inID, inScope, inElement);
            return noErr;
        }
        case kAudioUnitProperty_SetRenderCallback: {
            if (inDataSize < sizeof(AURenderCallbackStruct)) {
                return kAudioUnitErr_InvalidPropertyValue;
            }
            const AURenderCallbackStruct *cb = static_cast<const AURenderCallbackStruct *>(inData);
            plugIn->inputCallback = cb->inputProc;
            plugIn->inputCallbackRefCon = cb->inputProcRefCon;
            plugIn->hasInputConnection = (cb->inputProc != nullptr);
            KittNotifyPropertyListeners(plugIn, inID, inScope, inElement);
            return noErr;
        }
        case kAudioUnitProperty_MakeConnection: {
            if (inDataSize < sizeof(AudioUnitConnection)) {
                return kAudioUnitErr_InvalidPropertyValue;
            }
            const AudioUnitConnection *conn = static_cast<const AudioUnitConnection *>(inData);
            plugIn->inputConnection = *conn;
            if (conn->sourceAudioUnit != nullptr) {
                plugIn->inputCallback = nullptr;
                plugIn->inputCallbackRefCon = nullptr;
                plugIn->hasInputConnection = YES;
            } else {
                plugIn->inputCallback = nullptr;
                plugIn->inputCallbackRefCon = nullptr;
                plugIn->hasInputConnection = NO;
            }
            KittNotifyPropertyListeners(plugIn, inID, inScope, inElement);
            return noErr;
        }
        case kAudioUnitProperty_PresentPreset: {
            if (inDataSize < sizeof(AUPreset)) {
                return kAudioUnitErr_InvalidPropertyValue;
            }
            KittNotifyPropertyListeners(plugIn, inID, inScope, inElement);
            return noErr;
        }
        case kAudioUnitProperty_ClassInfo: {
            if (inDataSize < sizeof(CFPropertyListRef)) {
                return kAudioUnitErr_InvalidPropertyValue;
            }
            KittNotifyPropertyListeners(plugIn, inID, inScope, inElement);
            return noErr;
        }
        default:
            return kAudioUnitErr_InvalidProperty;
    }
}

static OSStatus KittAU_Render(void *inSelf,
                              AudioUnitRenderActionFlags *ioActionFlags,
                              const AudioTimeStamp *inTimeStamp,
                              UInt32 inOutputBusNumber,
                              UInt32 inNumberFrames,
                              AudioBufferList *ioData) {
    KittPlugInInstance *plugIn = KittGetPlugIn(inSelf);
    if (!plugIn || !plugIn->initialized || !plugIn->renderBlock) {
        return kAudioUnitErr_Uninitialized;
    }
    if (!ioData || ioData->mNumberBuffers == 0) {
        return kAudioUnitErr_InvalidPropertyValue;
    }

    UInt32 maxAllowed = std::max<UInt32>(1, (UInt32)plugIn->au.maximumFramesToRender);
    if (inNumberFrames > maxAllowed) {
        return kAudioUnitErr_TooManyFramesToProcess;
    }

    KittEnsureScratchBuffers(plugIn, ioData->mNumberBuffers, inNumberFrames);

    UInt32 frameBytes = inNumberFrames * sizeof(float);
    for (UInt32 i = 0; i < ioData->mNumberBuffers; i++) {
        AudioBuffer *buf = &ioData->mBuffers[i];
        if (buf->mData == nullptr) {
            buf->mData = plugIn->scratchBuffers[i].data();
            buf->mDataByteSize = frameBytes;
        } else if (buf->mDataByteSize == 0 || buf->mDataByteSize > frameBytes) {
            buf->mDataByteSize = frameBytes;
        }
        UInt32 bytesToZero = std::min<UInt32>(buf->mDataByteSize, frameBytes);
        std::memset(buf->mData, 0, bytesToZero);
    }

    if (plugIn->hasInputConnection && plugIn->inputConnection.sourceAudioUnit != nullptr) {
        OSStatus pullStatus = AudioUnitRender(plugIn->inputConnection.sourceAudioUnit,
                                              ioActionFlags,
                                              inTimeStamp,
                                              plugIn->inputConnection.sourceOutputNumber,
                                              inNumberFrames,
                                              ioData);
        if (pullStatus != noErr) {
            return pullStatus;
        }
    } else if (plugIn->inputCallback != nullptr) {
        OSStatus cbStatus = plugIn->inputCallback(plugIn->inputCallbackRefCon,
                                                  ioActionFlags,
                                                  inTimeStamp,
                                                  inOutputBusNumber,
                                                  inNumberFrames,
                                                  ioData);
        if (cbStatus != noErr) {
            return cbStatus;
        }
    }

    const float *leftSamples = nullptr;
    const float *rightSamples = nullptr;
    if (ioData->mNumberBuffers >= 1 && ioData->mBuffers[0].mData != nullptr) {
        leftSamples = static_cast<const float *>(ioData->mBuffers[0].mData);
    }
    if (ioData->mNumberBuffers >= 2 && ioData->mBuffers[1].mData != nullptr) {
        rightSamples = static_cast<const float *>(ioData->mBuffers[1].mData);
    }

    if (plugIn->au != nil && leftSamples != nullptr && inNumberFrames > 0) {
        [plugIn->au processStereoLeft:leftSamples right:rightSamples frameCount:(size_t)inNumberFrames];
    }

    return noErr;
}

static OSStatus KittPlugIn_Open(void *inSelf, AudioComponentInstance inInstance) {
    KittPlugInInstance *plugIn = KittGetPlugIn(inSelf);
    if (!plugIn || !plugIn->au) {
        return kAudioUnitErr_FailedInitialization;
    }
    plugIn->instance = inInstance;
    return noErr;
}

static OSStatus KittPlugIn_Close(void *inSelf) {
    KittPlugInInstance *plugIn = KittGetPlugIn(inSelf);
    if (!plugIn) {
        return noErr;
    }
    plugIn->renderBlock = nil;
    [plugIn->au deallocateRenderResources];
    plugIn->au = nil;
    plugIn->instance = nullptr;
    delete plugIn;
    return noErr;
}

static AudioComponentMethod KittPlugIn_Lookup(SInt16 selector) {
    switch (selector) {
        case kAudioUnitInitializeSelect:
            return (AudioComponentMethod)KittAU_Initialize;
        case kAudioUnitUninitializeSelect:
            return (AudioComponentMethod)KittAU_Uninitialize;
        case kAudioUnitGetPropertyInfoSelect:
            return (AudioComponentMethod)KittAU_GetPropertyInfo;
        case kAudioUnitGetPropertySelect:
            return (AudioComponentMethod)KittAU_GetProperty;
        case kAudioUnitSetPropertySelect:
            return (AudioComponentMethod)KittAU_SetProperty;
        case kAudioUnitAddPropertyListenerSelect:
            return (AudioComponentMethod)KittAU_AddPropertyListener;
        case kAudioUnitRemovePropertyListenerSelect:
            return (AudioComponentMethod)KittAU_RemovePropertyListener;
        case kAudioUnitRemovePropertyListenerWithUserDataSelect:
            return (AudioComponentMethod)KittAU_RemovePropertyListenerWithUserData;
        case kAudioUnitResetSelect:
            return (AudioComponentMethod)KittAU_Reset;
        case kAudioUnitRenderSelect:
            return (AudioComponentMethod)KittAU_Render;
        default:
            return nullptr;
    }
}

__attribute__((visibility("default")))
AudioComponentPlugInInterface *KittVisualizerAUFactory(const AudioComponentDescription *inDesc) {
    AudioComponentDescription desc = {0};
    if (inDesc != nullptr) {
        desc = *inDesc;
    } else {
        desc.componentType = 'aufx';
        desc.componentSubType = 'KTVZ';
        desc.componentManufacturer = 'RWAV';
    }

    NSError *err = nil;
    KittVisualizerAU *au = [[KittVisualizerAU alloc] initWithComponentDescription:desc options:0 error:&err];
    if (au == nil || err != nil) {
        return nullptr;
    }

    KittPlugInInstance *plugIn = new KittPlugInInstance();
    plugIn->instance = nullptr;
    plugIn->au = au;
    plugIn->renderBlock = nil;
    plugIn->initialized = NO;
    plugIn->sampleRate = 44100.0;
    plugIn->inputChannels = 2;
    plugIn->outputChannels = 2;
    plugIn->inputCallback = nullptr;
    plugIn->inputCallbackRefCon = nullptr;
    std::memset(&plugIn->inputConnection, 0, sizeof(plugIn->inputConnection));
    plugIn->hasInputConnection = NO;
    plugIn->interface.Open = KittPlugIn_Open;
    plugIn->interface.Close = KittPlugIn_Close;
    plugIn->interface.Lookup = KittPlugIn_Lookup;
    plugIn->interface.reserved = nullptr;

    return &plugIn->interface;
}

#ifdef __cplusplus
}
#endif