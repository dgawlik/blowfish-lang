/**
 * @file CommonCryptoError.h
 * @brief Minimal compatibility shim for Apple's `<CommonCrypto/CommonCryptoError.h>`.
 *
 * Provides the minimal CommonCrypto error-code declaration needed to compile
 * `mimalloc` (via `libmimalloc-sys`) against Zig's bundled Darwin headers when
 * the full macOS SDK headers are not present. Works alongside the sibling
 * `CommonRandom.h` header, which declares `CCRandomGenerateBytes` provided by
 * macOS `libSystem` so the system entropy source remains intact.
 */
#pragma once

/**
 * @brief Subset of CommonCrypto status codes exposed to `mimalloc`.
 *
 * Uses an anonymous `enum` rather than a `#define` macro to mirror Apple's
 * CommonCrypto header and provide `kCCSuccess` as an integer constant
 * expression. Other CommonCrypto error codes are intentionally omitted to keep
 * this shim minimal.
 */
enum {
    /** Status code indicating a CommonCrypto operation succeeded. */
    kCCSuccess = 0
};
