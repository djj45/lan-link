#import <Foundation/Foundation.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <CoreImage/CoreImage.h>
#import <CoreGraphics/CoreGraphics.h>
#import <ImageIO/ImageIO.h>
#include "macos_screen_capture.h"

uint8_t lan_sc_preflight_permission(void) {
    return CGPreflightScreenCaptureAccess() ? 1 : 0;
}

uint8_t lan_sc_request_permission(void) {
    return CGRequestScreenCaptureAccess() ? 1 : 0;
}

static SCStreamConfiguration *streamConfiguration(LanScreenSettings settings) {
    SCStreamConfiguration *config = [[SCStreamConfiguration alloc] init];
    config.width = settings.width;
    config.height = settings.height;
    config.minimumFrameInterval = CMTimeMake(1, (int32_t)settings.fps);
    config.pixelFormat = kCVPixelFormatType_32BGRA;
    config.showsCursor = settings.shows_cursor != 0;
    config.scalesToFit = YES;
    config.queueDepth = 3;
    return config;
}

static BOOL sameSettings(LanScreenSettings a, LanScreenSettings b) {
    return a.width == b.width && a.height == b.height && a.fps == b.fps
        && a.quality == b.quality && a.shows_cursor == b.shows_cursor;
}

@interface LanScreenStreamCapture : NSObject <SCStreamOutput, SCStreamDelegate>
@property (nonatomic, strong, nullable) SCStream *stream;
@property (nonatomic, strong) dispatch_queue_t sampleQueue;
@property (nonatomic, strong) CIContext *ciContext;
@property (nonatomic, assign) CGColorSpaceRef colorSpace;
@property (nonatomic, assign) const void *userData;
@property (nonatomic, assign) LanScreenSettingsCallback settings;
@property (nonatomic, assign) LanScreenFrameCallback callback;
@property (nonatomic, assign) LanScreenSettings activeSettings;
@property (nonatomic, assign) uint32_t sourceWidth;
@property (nonatomic, assign) uint32_t sourceHeight;
@property (nonatomic, assign) BOOL configuring;
@property (nonatomic, assign) uint8_t displayIndex;
@property (nonatomic, assign) uint8_t displayCount;
@property (nonatomic, assign) CGRect logicalFrame;
@property (atomic, assign) BOOL stopped;
@end

@implementation LanScreenStreamCapture

- (instancetype)init {
    self = [super init];
    if (self) {
        _sampleQueue = dispatch_queue_create("com.lancontrol.scstream", DISPATCH_QUEUE_SERIAL);
        _ciContext = [CIContext contextWithOptions:@{
            kCIContextUseSoftwareRenderer: @NO,
            kCIContextCacheIntermediates: @NO
        }];
        _colorSpace = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        if (!_colorSpace) {
            _colorSpace = CGColorSpaceCreateDeviceRGB();
        }
        _stopped = NO;
    }
    return self;
}

- (void)dealloc {
    if (_colorSpace) {
        CGColorSpaceRelease(_colorSpace);
        _colorSpace = NULL;
    }
}

// All stream state and both Rust callbacks live on sampleQueue. Read the
// newest request after each asynchronous operation, coalescing resizes even
// when the first subscribe is still waiting for the display list.
- (void)applyLatestSettings {
    if (self.stopped || !self.stream || self.configuring) {
        return;
    }
    LanScreenSettings next = self.settings(self.userData, self.sourceWidth, self.sourceHeight);
    if (!next.width || !next.height || sameSettings(self.activeSettings, next)) {
        return;
    }
    self.configuring = YES;
    [self.stream updateConfiguration:streamConfiguration(next) completionHandler:^(NSError *error) {
        dispatch_async(self.sampleQueue, ^{
            if (self.stopped) {
                return;
            }
            self.configuring = NO;
            if (!error) {
                self.activeSettings = next;
            } else {
                // Keep the working stream on failure. Don't loop on a
                // rejected size, but don't lose a newer request either.
                LanScreenSettings latest = self.settings(self.userData, self.sourceWidth, self.sourceHeight);
                if (sameSettings(latest, next)) {
                    return;
                }
            }
            [self applyLatestSettings];
        });
    }];
}

- (void)startDisplay:(SCDisplay *)display {
    self.logicalFrame = display.frame;
    // Keep input in display points even when encoding a smaller Retina frame.
    uint32_t width = (uint32_t)display.width;
    uint32_t height = (uint32_t)display.height;
    CGDisplayModeRef mode = CGDisplayCopyDisplayMode(display.displayID);
    if (mode) {
        size_t pixelW = CGDisplayModeGetPixelWidth(mode);
        size_t pixelH = CGDisplayModeGetPixelHeight(mode);
        if (pixelW >= width && pixelH >= height) {
            width = (uint32_t)pixelW;
            height = (uint32_t)pixelH;
        }
        CGDisplayModeRelease(mode);
    }
    self.sourceWidth = width;
    self.sourceHeight = height;
    LanScreenSettings initial = self.settings(self.userData, width, height);
    if (!initial.width || !initial.height) {
        self.stopped = YES;
        return;
    }
    self.activeSettings = initial;
    SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:display excludingWindows:@[]];
    SCStream *stream = [[SCStream alloc] initWithFilter:filter
                                        configuration:streamConfiguration(initial)
                                             delegate:self];
    NSError *error = nil;
    BOOL ok = [stream addStreamOutput:self
                                 type:SCStreamOutputTypeScreen
                   sampleHandlerQueue:self.sampleQueue
                                error:&error];
    if (!ok || error || self.stopped) {
        self.stopped = YES;
        return;
    }
    // Publish the stream only after startup. If the last viewer leaves
    // during startup, stop it once running without touching the Rust context.
    [stream startCaptureWithCompletionHandler:^(NSError *startError) {
        dispatch_async(self.sampleQueue, ^{
            if (startError) {
                self.stopped = YES;
                return;
            }
            if (self.stopped) {
                [stream stopCaptureWithCompletionHandler:nil];
                return;
            }
            self.stream = stream;
            [self applyLatestSettings];
        });
    }];
}

- (void)stream:(SCStream *)stream
didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
        ofType:(SCStreamOutputType)type {
    if (self.stopped || type != SCStreamOutputTypeScreen || !CMSampleBufferIsValid(sampleBuffer)) {
        return;
    }
    CVImageBufferRef pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer);
    if (!pixelBuffer) {
        return;
    }

    @autoreleasepool {
        size_t width = CVPixelBufferGetWidth(pixelBuffer);
        size_t height = CVPixelBufferGetHeight(pixelBuffer);
        if (width == 0 || height == 0) {
            return;
        }

        CIImage *ciImage = [CIImage imageWithCVImageBuffer:pixelBuffer];
        if (!ciImage) {
            return;
        }

        NSDictionary *options = @{
            (__bridge NSString *)kCGImageDestinationLossyCompressionQuality: @(self.activeSettings.quality)
        };
        NSData *jpegData = [self.ciContext JPEGRepresentationOfImage:ciImage
                                                          colorSpace:self.colorSpace
                                                             options:options];
        if (!jpegData || jpegData.length == 0 || self.stopped) {
            return;
        }

        LanScreenFrameMeta meta;
        meta.display_index = self.displayIndex;
        meta.display_count = self.displayCount;
        meta.pixel_width = (uint16_t)(width > 65535 ? 65535 : width);
        meta.pixel_height = (uint16_t)(height > 65535 ? 65535 : height);
        meta.logical_x = self.logicalFrame.origin.x;
        meta.logical_y = self.logicalFrame.origin.y;
        meta.logical_width = self.logicalFrame.size.width;
        meta.logical_height = self.logicalFrame.size.height;

        if (self.callback && !self.stopped) {
            self.callback(
                self.userData,
                (const uint8_t *)jpegData.bytes,
                (size_t)jpegData.length,
                meta
            );
        }
    }
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    self.stopped = YES;
}

@end

void *lan_sc_stream_start(
    uint32_t display_index,
    const void *user_data,
    LanScreenSettingsCallback settings,
    LanScreenFrameCallback callback
) {
    LanScreenStreamCapture *capturer = [[LanScreenStreamCapture alloc] init];
    capturer.userData = user_data;
    capturer.settings = settings;
    capturer.callback = callback;

    [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                               onScreenWindowsOnly:YES
                                                 completionHandler:^(SCShareableContent * _Nullable content, NSError * _Nullable error) {
        dispatch_async(capturer.sampleQueue, ^{
            if (error || !content || content.displays.count == 0 || capturer.stopped) {
                capturer.stopped = YES;
                return;
            }
            NSUInteger total = content.displays.count;
            NSUInteger idx = (display_index < total) ? display_index : 0;
            capturer.displayIndex = (uint8_t)idx;
            capturer.displayCount = (uint8_t)(total > 255 ? 255 : total);
            [capturer startDisplay:content.displays[idx]];
        });
    }];

    return (__bridge_retained void *)capturer;
}

uint8_t lan_sc_stream_update(void *handle) {
    LanScreenStreamCapture *capturer = (__bridge LanScreenStreamCapture *)handle;
    if (!capturer || capturer.stopped) {
        return 0;
    }
    dispatch_async(capturer.sampleQueue, ^{
        [capturer applyLatestSettings];
    });
    return 1;
}

void lan_sc_stream_stop(void *handle) {
    if (!handle) {
        return;
    }
    LanScreenStreamCapture *capturer = (__bridge_transfer LanScreenStreamCapture *)handle;
    capturer.stopped = YES;
    // Drain callbacks unconditionally, including during asynchronous startup.
    // Rust drops its context immediately after this function returns.
    dispatch_sync(capturer.sampleQueue, ^{
        capturer.callback = NULL;
        capturer.settings = NULL;
        capturer.userData = NULL;
        SCStream *stream = capturer.stream;
        capturer.stream = nil;
        [stream stopCaptureWithCompletionHandler:nil];
    });
}
