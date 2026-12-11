#include <jni.h>
#include <a{b>
#define BODY(x) { x }
#define SKIKO_EXPORT extern "C"

static const char* kRaw = R"x(a)" { b)x";
static const int kBig = 1'000;

extern "C" JNIEXPORT jlong JNICALL Java_org_p_PaintKt_Paint_1nMake(JNIEnv* env, jclass) {
    return kBig;
}

extern "C" JNIEXPORT void JNICALL Java_org_p_PaintKt_Paint_1nOverloaded__I(JNIEnv* env, jclass, jint x) {
    Java_p_OpenGLApi_glFinish(env, nullptr);
}

extern "C" JNIEXPORT void JNICALL Java_org_p_PaintKt_Paint_1nPublic(JNIEnv* env, jclass) {}

extern "C" JNIEXPORT jlong JNICALL Java_p_RefCnt__1nGetFinalizer(JNIEnv* env, jclass) {
    return 0;
}

extern "C" JNIEXPORT void JNICALL Java_p_OpenGLApi_glFinish(JNIEnv* env, jobject) {}

extern "C" JNIEXPORT void JNICALL Java_p_OpenGLApi_00024Inner_inner(JNIEnv* env, jobject) {}

extern "C" JNIEXPORT void JNICALL Java_p_EmptyKt_later(JNIEnv* env, jclass) {}

extern "C" JNIEXPORT void JNICALL Java_p_Bindings_real(JNIEnv* env, jclass) {}

extern "C" JNIEXPORT void JNICALL Java_p_Bindings_renamed(JNIEnv* env, jclass) {}

extern "C" JNIEXPORT jlong JNICALL Java_org_example_Outer_make(JNIEnv* env, jclass, jint x) {
    return x;
}

extern "C" JNIEXPORT void JNICALL Java_org_example_Outer_00024Inner_draw_1it(JNIEnv* env, jobject, jstring s) {}

// No Java or Kotlin declaration.
extern "C" JNIEXPORT void JNICALL Java_p_Dead_f(JNIEnv* env, jclass) {}
