#ifndef KittAuBridge_h
#define KittAuBridge_h

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct AuAnalyzerHandle AuAnalyzerHandle;

AuAnalyzerHandle *kitt_au_create(float sample_rate, uint32_t bands);
void kitt_au_destroy(AuAnalyzerHandle *handle);
void kitt_au_configure(AuAnalyzerHandle *handle, float sample_rate, uint32_t bands);
void kitt_au_process_stereo(AuAnalyzerHandle *handle, const float *left, const float *right, size_t frames);
size_t kitt_au_read_norm_meters(const AuAnalyzerHandle *handle, float *out_levels, float *out_peaks, size_t max_bands);

#ifdef __cplusplus
}
#endif

#endif /* KittAuBridge_h */