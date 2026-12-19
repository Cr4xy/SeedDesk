// SeedDesk-written narrow bridge to the maintained system ZXing library.
// SPDX-License-Identifier: MIT
#include <ZXing/ReadBarcode.h>
#include <cstdint>
#include <limits>
#include <memory>
#include <new>
#include <utility>

namespace {
using Results = decltype(ZXing::ReadBarcodes(std::declval<const ZXing::ImageView&>(),
                                           std::declval<const ZXing::ReaderOptions&>()));
}

// Status: 0 success, 1 invalid args, 2 alloc, 3 decode error; C++ owns memory until sdqr_free,
// views lack NUL.
extern "C" int sdqr_decode(const uint8_t* pixels, size_t length, int width, int height,
                           void** answer) noexcept
{
    if (!answer)
        return 1;
    *answer = nullptr;
    const auto limit = std::numeric_limits<int>::max();
    // ZXing uses signed int indices/products and rounds hybrid blocks by +7.
    if (!pixels || width <= 0 || height <= 0 || width > limit - 7 || height > limit - 7 ||
        uint64_t(width) * uint64_t(height) > uint64_t(limit) ||
        uint64_t(width) * uint64_t(height) != length)
        return 1;
    try {
        ZXing::ReaderOptions options;
        options.setFormats(ZXing::BarcodeFormat::QRCode);
        options.setReturnErrors(true);
        // 0 means unlimited in supported ZXing 2.2.1 and 3.x. The default is 255.
        options.setMaxNumberOfSymbols(0);
        auto results = std::make_unique<Results>(ZXing::ReadBarcodes(
            ZXing::ImageView(pixels, width, height, ZXing::ImageFormat::Lum), options));
        *answer = results.release();
        return 0;
    } catch (const std::bad_alloc&) {
        return 2;
    } catch (...) {
        return 3;
    }
}

extern "C" size_t sdqr_count(const void* answer) noexcept
{
    return answer ? static_cast<const Results*>(answer)->size() : 0;
}

extern "C" int sdqr_at(const void* answer, size_t index, uint8_t* valid,
                       const uint8_t** bytes, size_t* length) noexcept
{
    if (!answer || !valid || !bytes || !length)
        return 1;
    *valid = 0;
    *bytes = nullptr;
    *length = 0;
    try {
        const auto& results = *static_cast<const Results*>(answer);
        if (index >= results.size())
            return 1;
        const auto& result = results[index];
        if (result.isValid()) {
            const auto& payload = result.bytes();
            *valid = 1;
            *bytes = payload.data();
            *length = payload.size();
        }
        return 0;
    } catch (const std::bad_alloc&) {
        return 2;
    } catch (...) {
        return 3;
    }
}

extern "C" void sdqr_free(void* answer) noexcept
{
    delete static_cast<Results*>(answer);
}
