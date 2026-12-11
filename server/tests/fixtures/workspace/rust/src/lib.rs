//! Rust exports: only `#[no_mangle]` and `#[export_name]` functions have an unmangled symbol.

use jni::JNIEnv;
use jni::objects::JClass;

/* A nested /* block */ comment: #[no_mangle] fn in_comment() {} */

#[unsafe(no_mangle)]
pub extern "system" fn Java_p_RustBridge_hello<'local>(_env: JNIEnv<'local>, _class: JClass<'local>) {
    let _lifetime: &'static str = r#"raw "string" with } and #[no_mangle] fn in_string() {}"#;
    let _char = '}';
}

#[no_mangle]
pub extern "C" fn rust_sym() -> u32 {
    'outer: loop {
        break 'outer 1_000u32;
    }
}

#[export_name = "renamed_sym"]
extern "C" fn x() {}

// The symbol of an `extern "C"` function without `#[no_mangle]` is mangled.
pub extern "C" fn not_exported() {}

unsafe extern "C" {
    fn imported();
}
