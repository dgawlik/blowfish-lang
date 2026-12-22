/**
 * @file geometry.h
 * @brief C ABI declarations for the companion `geometry.bf` Blowfish example.
 *
 * This header illustrates how a C host declares and interacts with a Blowfish
 * module compiled with `extern "C"` exports and linked against `libbf_rt`.
 * Specifically, it demonstrates:
 * - Matching a Blowfish `repr(C)` struct layout (`Point`).
 * - Lowering Blowfish parameter-passing modes to C signatures:
 *   - By value (`a: Point`) maps to `Point a`.
 *   - Mutable borrow (`mut p: Point`) maps to a mutable pointer `Point *p`.
 *   - Shared borrow (`ref p: Point`) maps to a const pointer `const Point *p`.
 * - Declaring the `bf_rt_init()` runtime bootstrap entry point for C hosts
 *   before invoking Blowfish functions that rely on runtime state.
 */

#ifndef GEOMETRY_H
#define GEOMETRY_H

/**
 * @brief Two-dimensional Cartesian point with C-compatible layout.
 *
 * Mirrors `repr(C) type Point = { x: f64, y: f64 }` in `geometry.bf`. Field
 * order, alignment, and IEEE-754 double-precision representation match the
 * Blowfish definition directly so values can cross the C ABI by value or by
 * pointer without marshaling.
 */
typedef struct {
    double x; /**< Horizontal (x-axis) coordinate. */
    double y; /**< Vertical (y-axis) coordinate. */
} Point;

/**
 * @brief Initializes the Blowfish runtime library (`libbf_rt`).
 *
 * Idempotent, thread-safe process startup hook exported by `bf-rt`. It
 * initializes the per-process random SipHash-1-3 seed used by hashing,
 * maps, and `TypeOps` callbacks (`mimalloc` initializes itself lazily on the
 * first allocation).
 *
 * C hosts should invoke this before calling Blowfish exports that depend on
 * runtime services; calling it multiple times or concurrently from multiple
 * threads is safe.
 */
void bf_rt_init(void);

/**
 * @brief Computes the midpoint between two points.
 *
 * Mirrors `pub extern "C" fn midpoint(a: Point, b: Point) -> Point` in
 * `geometry.bf`, demonstrating by-value passing and returning of a `repr(C)`
 * struct across the C ABI.
 *
 * @param a First endpoint.
 * @param b Second endpoint.
 * @return A new `Point` whose coordinates are the arithmetic mean of `a` and `b`.
 */
Point midpoint(Point a, Point b);

/**
 * @brief Translates a point in place by the given offsets.
 *
 * Mirrors `pub extern "C" fn translate(mut p: Point, dx: f64, dy: f64)` in
 * `geometry.bf`. Blowfish's `mut` parameter lowers to a mutable pointer so
 * updates to `p->x` and `p->y` are visible to the caller.
 *
 * @param p Non-null pointer to the point to modify in place. Passing `NULL`
 *          causes undefined behavior because `geometry.bf` accesses both
 *          fields unconditionally.
 * @param dx Offset to add to `p->x`.
 * @param dy Offset to add to `p->y`.
 */
void translate(Point *p, double dx, double dy);

/**
 * @brief Reads the x-coordinate of a point without modifying it.
 *
 * Mirrors `pub extern "C" fn read_x(ref p: Point) -> f64` in `geometry.bf`.
 * Blowfish's immutable `ref` parameter lowers to a `const` pointer.
 *
 * @param p Non-null pointer to the point to inspect. Passing `NULL` causes
 *          undefined behavior because `geometry.bf` dereferences `p` directly.
 * @return Value of `p->x`.
 */
double read_x(const Point *p);

#endif
