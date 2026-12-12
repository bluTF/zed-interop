package calls

/*
#include <stdlib.h>
void missing(void);
*/
import "C"

func call() {
	C.free(nil)
	C.malloc(1)
	C.missing()
}
