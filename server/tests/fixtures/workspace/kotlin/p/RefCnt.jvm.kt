package p

class RefCnt {
    fun f() {}

    companion object {
        @JvmStatic
        external fun _nGetFinalizer(): Long
    }
}
