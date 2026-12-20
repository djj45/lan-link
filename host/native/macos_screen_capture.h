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

typedef struct {
    uint32_t width;
    uint32_t height;
    uint32_t fps;
    float quality;
    uint32_t shows_cursor;
} LanScreenSettings;

typedef LanScreenSettings (*LanScreenSettingsCallback)(
    const void *user_data,
    uint32_t source_width,
    uint32_t source_height
);

typedef void (*LanScreenFrameCallback)(
    const void *user_data,
    const uint8_t *jpeg_ptr,
    size_t jpeg_len,
    LanScreenFrameMeta meta
);

uint8_t lan_sc_preflight_permission(void);
uint8_t lan_sc_request_permission(void);

void *lan_sc_stream_start(
    uint32_t display_index,
    const void *user_data,
    LanScreenSettingsCallback settings,
    LanScreenFrameCallback callback
);

uint8_t lan_sc_stream_update(void *handle);
void lan_sc_stream_stop(void *handle);

#ifdef __cplusplus
}
#endif
