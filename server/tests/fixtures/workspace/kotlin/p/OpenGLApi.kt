package p

object OpenGLApi {
    external fun glFinish()

    class Inner(val x: Int) : Base() {
        external fun inner()
    }
}
