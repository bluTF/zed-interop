// P/Invoke declarations: the runtime binds each to the native function named by its entry point.
using System.Runtime.InteropServices;

namespace Sample.Internal;

// [DllImport("native")] static extern void InComment();
internal static partial class NativeMethods
{
    private const string Lib = "native";

    [DllImport(Lib, CallingConvention = CallingConvention.Cdecl)]
    public static extern int cs_add(int a, int b);

    [LibraryImport(Lib, EntryPoint = "cs_renamed")]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static partial bool Renamed([MarshalAs(UnmanagedType.LPStr)] string s);

#if RUST
    [DllImport("rust", EntryPoint = "rust_sym")]
#else
    [DllImport("rust", EntryPoint = @"rust_sym")]
#endif
    public static extern uint RustSym();

    // Not implemented anywhere: unmatched, and private (callers only in this file).
    [DllImport(Lib)]
    static extern void cs_missing();

    // An entry point given by a constant of another file is not resolved: no key.
    [DllImport(Lib, EntryPoint = Names.Computed)]
    public static extern void Computed();

    static string Text => $"{cs_add(1, 2)} {@"verbatim ""}"" "} {"""raw } " { """}";

    static void UseMissing() => cs_missing();

    // An entry point given by constants of this file.
    private const string Prefix = "cs_";

    [DllImport(Lib, EntryPoint = Prefix + nameof(add))]
    public static extern int AddByConstant(int a, int b);

    [LibraryImport(Lib)]
    public static partial int cs_count_get();

    [LibraryImport(Lib)]
    public static partial void cs_count_set(int value);
}
