#pragma once
#include <stdint.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

#define LAN_SC_FRAME_SKIP 0
#define LAN_SC_FRAME_FULL_JPEG 1
#define LAN_SC_FRAME_JPEG_WITH_REGION_PNG 2
#define LAN_SC_FRAME_DEFER_SETTLE 3

typedef struct {
    uint8_t display_index;
    uint8_t display_count;
    uint8_t is_clean_base;
    uint8_t _pad1;
    uint16_t pixel_width;
    uint16_t pixel_height;
    uint16_t region_x;
    uint16_t region_y;
    uint16_t region_w;
    uint16_t region_h;
    uint32_t region_base_seq;
    uint32_t _pad2;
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
    float motion_quality;
    uint32_t shows_cursor;
    uint32_t regions;
} LanScreenSettings;

typedef struct {
    float jpeg_quality;
    uint32_t region_base_seq;
    uint16_t region_x;
    uint16_t region_y;
    uint16_t region_w;
    uint16_t region_h;
    uint8_t kind;
    uint8_t arm_settle;
    uint8_t is_clean_base;
    uint8_t _pad;
} LanScreenFramePlan;

typedef LanScreenSettings (*LanScreenSettingsCallback)(
    const void *user_data,
    uint32_t source_width,
    uint32_t source_height
);

typedef LanScreenFramePlan (*LanScreenPlanCallback)(
    const void *user_data,
    const uint8_t *bgra_ptr,
    size_t bytes_per_row,
    uint16_t pixel_width,
    uint16_t pixel_height,
    LanScreenSettings settings,
    uint8_t settle_pass
);

typedef void (*LanScreenFrameCallback)(
    const void *user_data,
    const uint8_t *jpeg_ptr,
    size_t jpeg_len,
    const uint8_t *region_png_ptr,
    size_t region_png_len,
    LanScreenFrameMeta meta
);

uint8_t lan_sc_preflight_permission(void);
uint8_t lan_sc_request_permission(void);
uint64_t lan_macos_pasteboard_change_count(void);

void *lan_sc_stream_start(
    uint32_t display_index,
    const void *user_data,
    LanScreenSettingsCallback settings,
    LanScreenPlanCallback plan_frame,
    LanScreenFrameCallback callback
);

uint8_t lan_sc_stream_update(void *handle);
void lan_sc_stream_stop(void *handle);

#ifdef __cplusplus
}
#endif
