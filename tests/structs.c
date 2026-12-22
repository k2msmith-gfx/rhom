#include <stdint.h>
#include <stdbool.h>
#include <string.h>
typedef struct { int32_t a, b; } Small;
typedef struct { int64_t a; double b; } Mid;
typedef struct { int64_t a, b, c; double d; } Big;
typedef struct { float x, y, z; } V3;
typedef struct { double a, b, c, d; } D4;
typedef struct { float x, y; int32_t n; } Mix;
typedef struct { uint8_t a; int16_t b; uint8_t c; double d; } Pad;
typedef struct { Small s; V3 v; bool on; } Nest;
typedef struct { const char *name; const Small *items; uint64_t count; } List;
typedef struct { uint8_t r, g, b, a; } Color;

int32_t small_sum(Small s) { return s.a + s.b; }
Small small_make(int32_t a, int32_t b) { Small s = {a, b}; return s; }
double mid_sum(Mid m) { return m.a + m.b; }
Mid mid_make(int64_t a, double b) { Mid m = {a, b}; return m; }
double big_sum(Big x) { return x.a + x.b + x.c + x.d; }
Big big_make(int64_t a) { Big x = {a, a * 2, a * 3, a * 0.5}; return x; }
float v3_sum(V3 v) { return v.x + v.y + v.z; }
V3 v3_scale(V3 v, float k) { V3 r = {v.x * k, v.y * k, v.z * k}; return r; }
double d4_sum(D4 d) { return d.a + d.b + d.c + d.d; }
D4 d4_make(double a) { D4 d = {a, a + 1, a + 2, a + 3}; return d; }
double mix_sum(Mix m) { return m.x + m.y + m.n; }
Mix mix_make(float x, int32_t n) { Mix m = {x, x * 2, n}; return m; }
double pad_sum(Pad p) { return p.a + p.b + p.c + p.d; }
Pad pad_make(void) { Pad p = {200, -300, 7, 1.5}; return p; }
double nest_sum(Nest n) { return n.s.a + n.s.b + n.v.x + n.v.y + n.v.z + (n.on ? 100 : 0); }
Nest nest_make(void) { Nest n = {{1, 2}, {3, 4, 5}, true}; return n; }
int64_t list_sum(List l) { int64_t t = strlen(l.name); for (uint64_t i = 0; i < l.count; i++) t += l.items[i].a * l.items[i].b; return t; }
int64_t list_sum_p(const List *l) { return list_sum(*l); }
int32_t smalls(const Small *s, int32_t n) { int32_t t = 0; for (int i = 0; i < n; i++) t += s[i].a - s[i].b; return t; }
void small_out(Small *s) { s->a = 41; s->b = 42; }
uint32_t color_pack(Color c) { return c.r | c.g << 8 | c.b << 16 | (uint32_t)c.a << 24; }
Color color_make(uint8_t r) { Color c = {r, r + 1, r + 2, 255}; return c; }
/* after the registers are used up */
double many(int64_t a, int64_t b, int64_t c, int64_t d, int64_t e, int64_t f, int64_t g, Mid m, Small s, V3 v, Big x)
{ return a + b + c + d + e + f + g + m.a + m.b + s.a + s.b + v.x + v.y + v.z + x.a + x.d; }
double floats9(double a, double b, double c, double d, double e, double f, V3 v, D4 q, V3 w)
{ return a + b + c + d + e + f + v.x + v.y + v.z + q.a + q.b + q.c + q.d + w.x + w.y + w.z; }
/* callbacks */
int32_t cb_small(int32_t (*f)(Small, int32_t), int32_t k) { Small s = {k, k + 1}; return f(s, 10); }
Small cb_small_ret(Small (*f)(int32_t)) { return f(7); }
float cb_v3(V3 (*f)(V3, Big)) { V3 v = {1, 2, 3}; Big b = {10, 20, 30, 0.5}; V3 r = f(v, b); return r.x + r.y + r.z; }
double cb_big(Big (*f)(Mid)) { Mid m = {5, 2.5}; Big b = f(m); return b.a + b.b + b.c + b.d; }
double cb_mix(Mix (*f)(Mix, Pad)) { Mix m = {1.5, 2.5, 3}; Pad p = {1, 2, 3, 4.5}; Mix r = f(m, p); return r.x + r.y + r.n; }
