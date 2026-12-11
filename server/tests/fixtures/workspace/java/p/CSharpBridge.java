package p;

public class CSharpBridge {
  // Implemented in C#: [UnmanagedCallersOnly(EntryPoint = "Java_p_CSharpBridge_hello")].
  public static native void hello();
}
