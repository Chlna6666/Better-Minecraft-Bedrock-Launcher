#include <android/native_window_jni.h>
#include <jni.h>
#include <stddef.h>
#include <stdint.h>

/* Render only the linked test pattern. No paths, loaders or game files. */
JNIEXPORT jint JNICALL Java_org_bmcbl_android_GameHostActivity_render(
    JNIEnv *env, jclass type, jobject surface, jboolean touched) {
    (void) type;
    ANativeWindow *window = ANativeWindow_fromSurface(env, surface);
    if (window == NULL) return -1;
    int result = ANativeWindow_setBuffersGeometry(window, 0, 0, WINDOW_FORMAT_RGBA_8888);
    if (result == 0) {
        ANativeWindow_Buffer buffer;
        result = ANativeWindow_lock(window, &buffer, NULL);
        if (result == 0) {
            for (int y = 0; y < buffer.height; ++y) {
                uint32_t *row = (uint32_t *) buffer.bits + (size_t)y * (size_t)buffer.stride;
                for (int x = 0; x < buffer.width; ++x) {
                    const int cell = ((x / 72) ^ (y / 72)) & 1;
                    row[x] = touched
                        ? (cell ? 0xff4377e9u : 0xff315badu)
                        : (cell ? 0xff6ebd32u : 0xff428b22u);
                }
            }
            result = ANativeWindow_unlockAndPost(window);
        }
    }
    ANativeWindow_release(window);
    return result;
}
