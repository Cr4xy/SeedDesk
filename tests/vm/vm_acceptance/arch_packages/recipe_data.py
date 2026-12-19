"""Neutral host-requirement need IDs resolved via `Requirements.names_for_needs` before any build
(no built artifact or clock input). Extend whenever the runtime adds a native library dependency,
including dynamically loaded ones.
"""

NATIVE_LIBRARY_NEEDS = (
    "c-library", "c-compiler-runtime", "pixel-library", "drm-library",
    "wayland-development", "buffer-management", "egl-development", "gl-development",
    "x11-development", "font-rasterizer", "compression-library", "tls-library",
    "seat-library", "input-library", "device-library", "keyboard-development",
    "locale-library", "graphics-drivers", "egl-runtime", "gles-runtime",
    "egl-driver", "wayland-client", "keyboard-runtime", "authentication-library",
    "media-codecs", "media-devices", "media-filters", "media-formats", "media-utilities",
    "audio-resampling", "video-scaling", "video-encoding", "screen-sharing",
    "test-audio-library",
    # Paint's native QR reader and its distribution support libraries must
    # match the installed host providers just like the other linked inputs.
    "qr-reader-runtime", "qr-reader-support", "qr-reader-image-support",
    "qr-reader-compression-support",
    "remote-input-transport", "test-remote-input-client",
    # Dynamically loaded GIO modules and distribution GVfs/USB/FUSE libraries
    # must follow the same exact host-provider freeze as linked native inputs.
    "virtual-filesystem-client", "virtual-filesystem-daemon",
    "virtual-filesystem-libraries", "virtual-filesystem-mtp",
    "virtual-filesystem-camera", "virtual-filesystem-fuse", "gio-runtime",
    "usb-device-library", "usb-library", "mtp-library", "camera-library",
    "camera-port-library", "userspace-filesystem-library",
)
