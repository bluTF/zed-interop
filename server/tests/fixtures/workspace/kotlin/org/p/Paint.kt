package org.p

@ExternalSymbolName("org_p_Paint__1nMake")
private external fun Paint_nMake(): Long

private external fun Paint_nOverloaded(x: Int)

external fun Paint_nPublic()

fun usePaint(): Long {
    Paint_nOverloaded(1)
    Paint_nPublic()
    return Paint_nMake()
}
