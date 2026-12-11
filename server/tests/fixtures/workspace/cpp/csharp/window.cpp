// C++ definitions whose names are not C symbols: they must not implement the P/Invoke
// declarations of the same names in csharp/Sample/Internal/Win32.cs.
#include <windows.h>

Window::Window() : handle(nullptr), focused{false}, rect(GetWindowRect(nullptr)) {}

BOOL Window::GetWindowRect(RECT* rect) const { return TRUE; }

class Frame {
public:
    BOOL SetFocus() { return TRUE; }
};

namespace ui {
HWND GetFocus() { return nullptr; }
// C linkage inside a namespace: a C symbol.
extern "C" int cs_in_namespace(int x) { return x; }
}

namespace {
int cs_hidden() { return 0; }
}

static int cs_static() { return 0; }

TEST(Window, GetsItsRect) {
    EXPECT_TRUE(GetWindowRect(nullptr));
}

// Names in comments and strings are not symbols: cs_in_namespace
const char* name = "cs_in_namespace";
