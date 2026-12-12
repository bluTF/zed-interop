/* Implementations of the C# P/Invoke declarations in csharp/Sample/Internal/NativeMethods.cs. */
#include <stdbool.h>

int cs_add(int a, int b) {
    return a + b;
}

bool cs_renamed(const char* s) {
    return s != 0;
}

/* Declared, not defined here: implemented in C#. */
int cs_export(int x);

/* Entry points with the suffixes the runtime tries on Windows (csharp/Sample/Internal/Win32.cs). */
int cs_textW(const unsigned short* s) {
    return s != 0;
}

int cs_exactW(const unsigned short* s) {
    return s != 0;
}

#define PAIR(name) \
    int cs_##name##_get(void) { return 0; } \
    void cs_##name##_set(int value) {}
PAIR(count)
