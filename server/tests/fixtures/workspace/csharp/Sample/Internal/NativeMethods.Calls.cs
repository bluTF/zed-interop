// Another part of the partial class: unqualified calls here are calls of its P/Invokes.
namespace Sample.Internal;

internal static partial class NativeMethods
{
    internal static int Twice(int a) => cs_add(a, a);
}
