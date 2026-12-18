#pragma once
#include <stdint.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct {
    uint8_t display_index;
    uint8_t display_count;
    uint16_t pixel_width;
    uint16_t pixel_height;
    double logical_x;
    double logical_y;
    double logical_width;
    double logical_height;
} LanScreenFrameMeta;

typedef void (*LanScreenFrameCallback)(
    void *user_data,
    const uint8_t *jpeg_ptr,
    size_t jpeg_len,
    LanScreenFrameMeta meta
);

uint8_t lan_sc_preflight_permission(void);
uint8_t lan_sc_request_permission(void);

void *lan_sc_stream_start(
    uint32_t display_index,
    uint32_t max_width,
    uint32_t target_fps,
    float jpeg_quality,
    void *user_data,
    LanScreenFrameCallback callback
);

void lan_sc_stream_stop(void *handle);

#ifdef __cplusplus
}
#endif
