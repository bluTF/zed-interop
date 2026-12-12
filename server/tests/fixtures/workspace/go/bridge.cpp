#include "_cgo_export.h"

extern "C" int twice(int x) { return x * 2; }
int callback(int x) { return GoDouble(x); }
