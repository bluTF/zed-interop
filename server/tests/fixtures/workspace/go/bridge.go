package bridge

// int twice(int); int shared(int);
import "C"

//export GoDouble
func GoDouble(x C.int) C.int {
	return C.twice(x)
}

func callShared(x C.int) C.int {
	return C.shared(x)
}
