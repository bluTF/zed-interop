// Native AOT exports: methods with an EntryPoint are C symbols other languages link to.
using System;
using System.Runtime.InteropServices;
using Sample.Internal;

namespace Sample
{
    public static class Exports
    {
        [UnmanagedCallersOnly(EntryPoint = "cs_export")]
        public static int Export(int x) => NativeMethods.cs_add(x, 1);

        [UnmanagedCallersOnly(EntryPoint = "Java_p_CSharpBridge_hello")]
        public static void Hello(IntPtr env, IntPtr cls) { }

        // Callable only through a function pointer: not exported by name.
        [UnmanagedCallersOnly]
        public static void Callback() { }
    }
}
