package org.p

fun user(): String {
    Paint_nPublic()
    // Paint_nMake() is private to Paint.kt, so this call is not one of its callers.
    Paint_nMake()
    // Paint_nPublic() in a comment is not a call.
    return "${Paint_nPublic()}"
}
