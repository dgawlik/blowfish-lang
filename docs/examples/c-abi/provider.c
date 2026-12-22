/**
 * @file provider.c
 * @brief C-side implementation of `read_x` conforming to `geometry.h`.
 *
 * Supplies a C definition for `read_x(const Point *p)` matching the contract
 * declared in `geometry.h` (and the ABI signature of
 * `pub extern "C" fn read_x(ref p: Point) -> f64` in `geometry.bf`). It
 * illustrates how a C provider operates directly on the shared `repr(C)`
 * `Point` layout across the C ABI without marshaling, accepting a borrowed
 * `const Point *` parameter.
 *
 * @note Do not link this file into the same binary as compiled `geometry.bf`
 *       as-is, because both define the external symbol `read_x`.
 */

#include "geometry.h"

/**
 * @brief Reads the x-coordinate of a point without modifying it.
 *
 * Implements the `read_x` declaration from `geometry.h`. The `const`
 * qualifier enforces read-only access at the C interface level, matching
 * Blowfish's immutable `ref p: Point` parameter-passing mode.
 *
 * @param p Non-null pointer to an initialized `Point`. Passing `NULL` causes
 *          undefined behavior because `p` is dereferenced unconditionally.
 * @return The `x` coordinate (`p->x`) as an IEEE-754 double.
 */
double read_x(const Point *p) {
    /* Direct field read; caller guarantees `p` is non-null and initialized. */
    return p->x;
}
