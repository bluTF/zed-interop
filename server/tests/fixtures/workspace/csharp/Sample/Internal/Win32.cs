// Declarations of functions implemented by the system or by C/C++ code with C linkage.
using System;
using System.Runtime.InteropServices;

namespace Sample.Internal;

internal static class Win32
{
    [DllImport("user32", ExactSpelling = true)]
    public static extern bool GetWindowRect(IntPtr hwnd, out Rect rect);

    [DllImport("user32", ExactSpelling = true)]
    public static extern IntPtr SetFocus(IntPtr hwnd);

    [DllImport("user32", ExactSpelling = true)]
    public static extern IntPtr GetFocus();

    [DllImport("native")]
    public static extern int cs_in_namespace(int x);

    [DllImport("native")]
    public static extern int cs_hidden();

    [DllImport("native")]
    public static extern int cs_static();

    // On Windows the runtime also tries `cs_textW`, unless the spelling is exact.
    [DllImport("native", CharSet = CharSet.Unicode)]
    public static extern int cs_text(string s);

    [DllImport("native", CharSet = CharSet.Unicode, ExactSpelling = true)]
    public static extern int cs_exact(string s);
}
