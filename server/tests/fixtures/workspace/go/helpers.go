package bridge

/*
typedef int count;
static inline int addOne(int x) { return x + 1; }
int shared(int x) { return x; }
#include "math.h"
int rust_increment(int);
*/
import "C"

func increment(x int) int {
	return int(C.addOne(C.int(C.count(x))))
}

func combined(x C.int) C.int {
	return C.rust_increment(C.plusTwo(x))
}
