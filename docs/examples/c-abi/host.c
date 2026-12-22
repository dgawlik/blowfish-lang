/**
 * @file host.c
 * @brief Minimal C host demonstrating interoperability with `geometry.bf`.
 *
 * Companion driver to `geometry.h` and `geometry.bf`. It exercises the
 * Blowfish C ABI end to end from a C entry point:
 * - Bootstrapping the Blowfish runtime with `bf_rt_init()` before calling
 *   exported Blowfish functions.
 * - Constructing and copying a `repr(C)` struct (`Point`) directly on the
 *   C stack with no marshaling.
 * - Invoking all three parameter-passing modes exposed by `geometry.bf`:
 *   mutable borrow (`translate`), by-value pass/return (`midpoint`), and
 *   immutable borrow (`read_x`).
 *
 * Expected standard output when linked against compiled `geometry.bf` and
 * `libbf_rt`: `x = 5, mid = 3.5`.
 */

#include <stdio.h>
#include "geometry.h"

/**
 * @brief Entry point exercising the `geometry.bf` C ABI exports.
 *
 * Initializes the Blowfish runtime, initializes a `Point`, preserves its
 * original value before translating it in place, computes the midpoint
 * between the original and translated points, and prints the resulting
 * x-coordinates to `stdout`.
 *
 * @return Exit status `0` on normal completion.
 */
int main(void) {
    /* Bootstrap Blowfish runtime state before invoking any Blowfish exports. */
    bf_rt_init();

    Point p = { 2.0, 1.0 };
    /* Snapshot `p` by value prior to in-place mutation so `midpoint` spans old -> new. */
    Point old = p;

    /* Mutable borrow (`mut p: Point` -> `Point *`): updates `p` to (5.0, 1.0). */
    translate(&p, 3.0, 0.0);
    /* By-value pass and return (`a: Point, b: Point -> Point`): yields (3.5, 1.0). */
    Point mid = midpoint(old, p);
    /* Shared borrow (`ref p: Point` -> `const Point *`): reads `p.x` without mutation. */
    printf("x = %.0f, mid = %.1f\n", read_x(&p), mid.x);
    return 0;
}
