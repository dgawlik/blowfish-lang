typedef struct { double x, y; } Point;
void bf_rt_init(void);
void translate(Point *p, double dx, double dy);
double read_x(const Point *p);
