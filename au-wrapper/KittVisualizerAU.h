#ifndef KittVisualizerAU_h
#define KittVisualizerAU_h

#import <AudioToolbox/AudioToolbox.h>

@interface KittVisualizerAU : AUAudioUnit
@property (nonatomic, assign) uint32_t bandCount;
@end

#endif /* KittVisualizerAU_h */