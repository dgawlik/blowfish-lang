/**
 * @file CommonRandom.h
 * @brief Minimal declaration shim for macOS CommonCrypto random byte generation.
 *
 * Exposes the `CCRandomGenerateBytes` entry point from macOS `libSystem`
 * using only standard C headers (`<stddef.h>` for `size_t`), allowing C code
 * and foreign-function bindings targeting Darwin to compile without requiring
 * the full platform `CommonCrypto/CommonRandom.h` header.
 *
 * This header intentionally declares the symbol with external linkage only so
 * that linking always resolves to the operating system's native entropy source.
 */

#pragma once
#include <stddef.h>

/**
 * @brief Fill a buffer with cryptographically secure random bytes.
 *
 * Provided by macOS `libSystem` (CommonCrypto). Do not stub or shadow this
 * symbol—keep the system entropy source intact so callers receive OS-backed
 * cryptographic randomness.
 *
 * @param bytes Destination buffer to populate with random bytes. Must be
 *              valid for writes of at least @p count bytes.
 * @param count Number of random bytes to write to @p bytes.
 * @return Status code from CommonCrypto: `0` (`kCCSuccess`) on success, or a
 *         non-zero error status (e.g., `CCRNGStatus` / `CCCryptorStatus`) if
 *         random byte generation fails.
 */
extern int CCRandomGenerateBytes(void *bytes, size_t count);
