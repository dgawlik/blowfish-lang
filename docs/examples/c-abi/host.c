#include <stdio.h>
#include "geometry.h"

int main(void) {
    bf_rt_init();

    Point p = { 2.0, 1.0 };
    Point old = p;
    translate(&p, 3.0, 0.0);
    Point mid = midpoint(old, p);

    printf("x = %.0f, mid = %.1f\n", read_x(&p), mid.x);
    return 0;
}
