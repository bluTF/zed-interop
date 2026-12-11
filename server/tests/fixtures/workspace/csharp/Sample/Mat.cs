using Sample.Internal;

namespace Sample;

public sealed class Mat
{
    private readonly int value = NativeMethods.cs_add(1, 2);

    public bool Rename(string s) => NativeMethods.Renamed(s);

    // An unrelated method with the same name: its calls are not calls of the P/Invoke.
    private static int cs_add(int a, int b) => a - b;

    private int Other() => cs_add(3, 4);
}
