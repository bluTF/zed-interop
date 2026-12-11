package p

// Implemented in C# by an [UnmanagedCallersOnly(EntryPoint = "cs_export")] method.
@ExternalSymbolName("cs_export")
external fun csExport(x: Int): Int
