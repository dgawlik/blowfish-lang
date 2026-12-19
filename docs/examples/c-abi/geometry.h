#ifndef GEOMETRY_H
#define GEOMETRY_H

typedef struct {
    double x;
    double y;
} Point;

void bf_rt_init(void);
Point midpoint(Point a, Point b);
void translate(Point *p, double dx, double dy);
double read_x(const Point *p);

#endif
