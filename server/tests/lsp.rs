//! End-to-end test: drives `interop-ls --stdio` like an editor over the fixture workspace.

use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const RECEIVE_TIMEOUT: Duration = Duration::from_secs(10);
const EXIT_TIMEOUT: Duration = Duration::from_secs(5);

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workspace")
}

/// Fixture URI as supplied by an editor, including a percent-encoded Windows drive colon.
fn uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    let path = path.to_str().expect("UTF-8 fixture path");
    #[cfg(windows)]
    let path = {
        uri.push('/');
        path.replace('\\', "/")
    };
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            write!(uri, "%{byte:02X}").expect("writing to a String cannot fail");
        }
    }
    uri
}

fn path_of(uri: &str) -> PathBuf {
    let encoded = uri.strip_prefix("file://").expect("file URI");
    #[cfg(windows)]
    let encoded = encoded
        .strip_prefix('/')
        .expect("absolute Windows file URI");
    let bytes = encoded.as_bytes();
    let mut decoded = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            decoded.push(u8::from_str_radix(&encoded[index + 1..index + 3], 16).expect("hex"));
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    PathBuf::from(String::from_utf8(decoded).expect("UTF-8 path"))
}

/// A running server. Dropping it kills the process if it is still running, so no test failure
/// leaves a server behind.
struct Session {
    child: Child,
    stdin: ChildStdin,
    messages: Receiver<Value>,
    next_id: i64,
    registrations: Vec<Value>,
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Session {
    fn start() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_interop-ls"))
            .arg("--stdio")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("failed to start interop-ls");
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let (sender, messages) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut length = None;
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => return,
                        Ok(_) => {}
                    }
                    let line = line.trim_end();
                    if line.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        length = value.trim().parse::<usize>().ok();
                    }
                }
                let Some(length) = length else {
                    return;
                };
                let mut body = vec![0; length];
                if reader.read_exact(&mut body).is_err() {
                    return;
                }
                let Ok(message) = serde_json::from_slice::<Value>(&body) else {
                    return;
                };
                if sender.send(message).is_err() {
                    return;
                }
            }
        });
        Self {
            child,
            stdin,
            messages,
            next_id: 0,
            registrations: Vec::new(),
        }
    }

    fn send(&mut self, message: &Value) {
        let body = serde_json::to_vec(message).expect("serializable message");
        write!(self.stdin, "Content-Length: {}\r\n\r\n", body.len()).expect("write header");
        self.stdin.write_all(&body).expect("write body");
        self.stdin.flush().expect("flush");
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    /// Sends a request and returns the whole response message, answering the server's own
    /// requests (watcher registration) while waiting.
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let message = match self.messages.recv_timeout(RECEIVE_TIMEOUT) {
                Ok(message) => message,
                Err(RecvTimeoutError::Timeout) => {
                    panic!("no response to {method} within {RECEIVE_TIMEOUT:?}")
                }
                Err(RecvTimeoutError::Disconnected) => {
                    panic!("server closed its output while waiting for {method}")
                }
            };
            if message.get("method").is_none() && message.get("id") == Some(&json!(id)) {
                return message;
            }
            if message.get("method") == Some(&json!("client/registerCapability")) {
                let request_id = message["id"].clone();
                self.registrations.push(message["params"].clone());
                self.send(&json!({ "jsonrpc": "2.0", "id": request_id, "result": null }));
            }
        }
    }

    /// Sends a position request and returns its locations as `relative/path:line:column`.
    fn locations(&mut self, method: &str, params: Value) -> Vec<String> {
        let response = self.request(method, params);
        assert!(
            response.get("error").is_none(),
            "{method} failed: {response}"
        );
        let result = &response["result"];
        if result.is_null() {
            return Vec::new();
        }
        let root = root();
        result
            .as_array()
            .unwrap_or_else(|| panic!("{method} returned {result}"))
            .iter()
            .map(|location| {
                let path = path_of(location["uri"].as_str().expect("location URI"));
                let start = &location["range"]["start"];
                let relative: Vec<_> = path
                    .strip_prefix(&root)
                    .unwrap_or(&path)
                    .iter()
                    .map(|part| part.to_string_lossy())
                    .collect();
                format!(
                    "{}:{}:{}",
                    relative.join("/"),
                    start["line"].as_u64().expect("line") + 1,
                    start["character"].as_u64().expect("character") + 1,
                )
            })
            .collect()
    }

    fn wait_for_exit(&mut self) -> ExitStatus {
        let deadline = Instant::now() + EXIT_TIMEOUT;
        loop {
            if let Some(status) = self.child.try_wait().expect("wait for interop-ls") {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "server did not exit within {EXIT_TIMEOUT:?}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Text document position params for `shift` UTF-16 units into the `occurrence`-th line
/// containing `needle` in the fixture file `relative`.
fn at(relative: &str, needle: &str, occurrence: usize, shift: usize) -> Value {
    let path = root().join(relative);
    let text = fs::read_to_string(&path).expect("fixture file");
    let (line, column) = text
        .lines()
        .enumerate()
        .filter_map(|(line, content)| {
            content
                .find(needle)
                .map(|column| (line, content[..column].encode_utf16().count()))
        })
        .nth(occurrence)
        .unwrap_or_else(|| panic!("{needle:?} not found in {relative}"));
    json!({
        "textDocument": { "uri": uri(&path) },
        "position": { "line": line, "character": column + shift },
    })
}

fn with_context(mut params: Value) -> Value {
    params["context"] = json!({ "includeDeclaration": true });
    params
}

#[test]
fn answers_navigation_requests_like_an_editor_expects() {
    let root = root();
    let mut session = Session::start();

    let initialize = session.request(
        "initialize",
        json!({
            "processId": null,
            "rootUri": uri(&root),
            "workspaceFolders": [{ "uri": uri(&root), "name": "workspace" }],
            "capabilities": {
                "workspace": { "didChangeWatchedFiles": { "dynamicRegistration": true } }
            },
        }),
    );
    let result = &initialize["result"];
    assert_eq!(result["serverInfo"]["name"], "interop-ls", "{initialize}");
    let capabilities = &result["capabilities"];
    assert_eq!(capabilities["definitionProvider"], true);
    assert_eq!(capabilities["implementationProvider"], true);
    assert_eq!(capabilities["referencesProvider"], true);
    assert_eq!(capabilities["textDocumentSync"], 1, "full document sync");
    session.notify("initialized", json!({}));

    let paint_kt = "kotlin/org/p/Paint.kt";
    let jvm_paint = "cpp/jvm/Paint.cc";
    let native_paint = "cpp/native/Paint.cc";
    let implementations = ["cpp/jvm/Paint.cc:9:36", "cpp/native/Paint.cc:3:20"];

    assert_eq!(
        session.locations(
            "textDocument/definition",
            at(paint_kt, "fun Paint_nMake", 0, 6)
        ),
        implementations,
        "Kotlin declaration -> definition"
    );
    assert_eq!(
        session.locations(
            "textDocument/definition",
            at(paint_kt, "return Paint_nMake", 0, 9)
        ),
        implementations,
        "Kotlin call site -> definition"
    );
    assert_eq!(
        session.locations(
            "textDocument/definition",
            at(jvm_paint, "Java_org_p_PaintKt_Paint_1nPublic", 0, 2)
        ),
        ["kotlin/org/p/Paint.kt:8:14"],
        "C JNI function -> definition"
    );
    assert_eq!(
        session.locations(
            "textDocument/references",
            with_context(at(jvm_paint, "Java_org_p_PaintKt_Paint_1nPublic", 0, 2))
        ),
        [
            "kotlin/org/p/Paint.kt:8:14",
            "kotlin/org/p/Paint.kt:12:5",
            "kotlin/org/p/PaintUser.kt:4:5",
            "kotlin/org/p/PaintUser.kt:8:15",
        ],
        "C JNI function -> references"
    );
    assert_eq!(
        session.locations(
            "textDocument/references",
            with_context(at(jvm_paint, "Java_org_example_Outer_make", 0, 2))
        ),
        [
            "java/org/example/Outer.java:4:30",
            "java/org/example/Outer.java:13:5",
        ],
        "C JNI function -> Java references"
    );
    assert_eq!(
        session.locations(
            "textDocument/implementation",
            at("kotlin/p/RefCnt.jvm.kt", "_nGetFinalizer", 0, 1)
        ),
        ["cpp/jvm/Paint.cc:19:36"],
        "Kotlin companion member -> implementation"
    );
    assert_eq!(
        session.locations(
            "textDocument/definition",
            at(native_paint, "org_p_Paint__1nMake", 0, 2)
        ),
        ["kotlin/org/p/Paint.kt:4:22"],
        "@ExternalSymbolName C function -> definition"
    );
    assert_eq!(
        session.locations(
            "textDocument/definition",
            at("cpp/jvm/Utf.cc", "Java_p_UtfKt_utf", 0, 0)
        ),
        ["kotlin/p/Utf.kt:3:24"],
        "UTF-16 columns"
    );
    for (path, needle, shift, expected) in [
        ("go/helpers.go", "C.rust_increment", 3, "go/math.rs:2:4"),
        ("go/math.rs", "rust_increment", 1, "go/helpers.go:17:11"),
        ("go/helpers.go", "C.plusTwo", 3, "go/math.h:1:19"),
        ("go/math.h", "plusTwo", 1, "go/helpers.go:17:28"),
        ("go/helpers.go", "C.addOne", 3, "go/helpers.go:5:19"),
        ("go/helpers.go", "int addOne", 5, "go/helpers.go:13:15"),
        ("go/bridge.go", "C.shared", 3, "go/helpers.go:6:5"),
        ("go/helpers.go", "int shared", 5, "go/bridge.go:12:11"),
        ("go/bridge.go", "C.twice", 3, "go/bridge.cpp:3:16"),
        ("go/bridge.cpp", "twice", 1, "go/bridge.go:8:11"),
        ("go/bridge.cpp", "GoDouble", 1, "go/bridge.go:7:6"),
        ("go/bridge.go", "func GoDouble", 6, "go/bridge.cpp:4:30"),
        (
            "go/bridge.go",
            "//export GoDouble",
            10,
            "go/bridge.cpp:4:30",
        ),
    ] {
        assert_eq!(
            session.locations("textDocument/definition", at(path, needle, 0, shift)),
            [expected],
            "{path} at {needle}"
        );
    }
    let native_methods = "csharp/Sample/Internal/NativeMethods.cs";
    assert_eq!(
        session.locations(
            "textDocument/definition",
            at(native_methods, "cs_count_set", 0, 1)
        ),
        ["cpp/csharp/native.c:27:6"],
        "P/Invoke -> argument of the macro generating the entry point"
    );
    assert_eq!(
        session.locations(
            "textDocument/definition",
            at("cpp/csharp/native.c", "PAIR(count)", 0, 6)
        ),
        [
            "csharp/Sample/Internal/NativeMethods.cs:44:31",
            "csharp/Sample/Internal/NativeMethods.cs:47:32",
        ],
        "one macro argument -> both P/Invoke declarations"
    );
    assert_eq!(
        session.locations(
            "textDocument/definition",
            at("csharp/Sample/Mat.cs", "NativeMethods.cs_add", 0, 15)
        ),
        ["cpp/csharp/native.c:4:5"],
        "C# call site in another namespace -> C implementation"
    );
    assert_eq!(
        session.locations(
            "textDocument/implementation",
            at(native_methods, "Renamed(", 0, 1)
        ),
        ["cpp/csharp/native.c:8:6"],
        "C# P/Invoke with EntryPoint -> C implementation"
    );
    assert_eq!(
        session.locations(
            "textDocument/references",
            with_context(at("cpp/csharp/native.c", "cs_add", 0, 1))
        ),
        [
            "csharp/Sample/Internal/NativeMethods.cs:12:30",
            "csharp/Sample/Internal/NativeMethods.cs:33:30",
            "csharp/Sample/Exports.cs:11:58",
            "csharp/Sample/Internal/NativeMethods.Calls.cs:6:41",
            "csharp/Sample/Mat.cs:7:48",
            "csharp/Sample/Internal/NativeMethods.cs:41:30",
        ],
        "C function -> C# declarations (also by constant entry point) and their callers"
    );
    assert_eq!(
        session.locations(
            "textDocument/definition",
            at("kotlin/p/CSharpSymbols.kt", "csExport", 0, 1)
        ),
        ["csharp/Sample/Exports.cs:11:27"],
        "@ExternalSymbolName -> C# UnmanagedCallersOnly export"
    );
    assert_eq!(
        session.locations(
            "textDocument/definition",
            at("csharp/Sample/Exports.cs", "void Hello", 0, 6)
        ),
        ["java/p/CSharpBridge.java:5:29"],
        "C# JNI export -> Java declaration"
    );
    assert_eq!(
        session.locations(
            "textDocument/definition",
            at(paint_kt, "@ExternalSymbolName(\"org_p_Paint__1nMake", 0, 25)
        ),
        implementations,
        "@ExternalSymbolName string -> definition"
    );
    assert_eq!(
        session.locations(
            "textDocument/implementation",
            at(native_methods, "EntryPoint = \"cs_renamed", 0, 16)
        ),
        ["cpp/csharp/native.c:8:6"],
        "EntryPoint string -> C implementation"
    );
    assert_eq!(
        session.locations(
            "textDocument/definition",
            at(native_methods, "{cs_add(1, 2)}", 0, 2)
        ),
        ["cpp/csharp/native.c:4:5"],
        "call in an interpolated string -> C implementation"
    );
    assert_eq!(
        session.locations(
            "textDocument/definition",
            at("cpp/csharp/window.cpp", "int cs_in_namespace", 0, 6)
        ),
        ["csharp/Sample/Internal/Win32.cs:19:30"],
        "extern \"C\" function in a namespace -> definition"
    );
    assert_eq!(
        session.locations(
            "textDocument/definition",
            at("cpp/csharp/native.c", "cs_textW", 0, 1)
        ),
        ["csharp/Sample/Internal/Win32.cs:29:30"],
        "C function with a W suffix -> DllImport without ExactSpelling"
    );
    assert_eq!(
        session.locations(
            "textDocument/definition",
            at(
                "csharp/Sample/Internal/NativeMethods.Calls.cs",
                "cs_add(a, a)",
                0,
                1
            )
        ),
        ["cpp/csharp/native.c:4:5"],
        "unqualified call in another part of the partial class -> C implementation"
    );
    for (relative, needle, shift, what) in [
        (
            "cpp/csharp/window.cpp",
            "symbols: cs_in_namespace",
            9,
            "comment",
        ),
        ("cpp/csharp/window.cpp", "\"cs_in_namespace", 1, "string"),
        (
            "cpp/csharp/window.cpp",
            "BOOL Window::GetWindowRect",
            14,
            "C++ member",
        ),
        (
            "cpp/csharp/window.cpp",
            "BOOL SetFocus",
            6,
            "C++ inline member",
        ),
        (
            "csharp/Sample/Mat.cs",
            "cs_add(3, 4)",
            0,
            "C# call of another type's method",
        ),
    ] {
        let position = at(relative, needle, 0, shift + 3);
        let result = session.request("textDocument/definition", position);
        assert!(result["result"].is_null(), "{what} -> null: {result}");
    }
    let unrelated = session.request("textDocument/definition", at(native_paint, "helper", 0, 1));
    assert!(
        unrelated.get("error").is_none() && unrelated["result"].is_null(),
        "unrelated C function -> null: {unrelated}"
    );
    let hover = session.request("textDocument/hover", at(paint_kt, "Paint_nMake", 0, 1));
    assert_eq!(
        hover["error"]["code"], -32601,
        "unsupported request: {hover}"
    );

    // Rename the Kotlin declaration in memory only: the link follows the open document.
    let paint_path = root.join(paint_kt);
    let source = fs::read_to_string(&paint_path).expect("fixture file");
    let paint_uri = uri(&paint_path);
    session.notify(
        "textDocument/didOpen",
        json!({ "textDocument": {
            "uri": paint_uri, "languageId": "kotlin", "version": 1, "text": source,
        } }),
    );
    session.notify(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": paint_uri, "version": 2 },
            "contentChanges": [{ "text": source.replace("Paint_nPublic", "Paint_nRenamed") }],
        }),
    );
    let public = at(jvm_paint, "Java_org_p_PaintKt_Paint_1nPublic", 0, 2);
    assert_eq!(
        session.locations("textDocument/definition", public.clone()),
        Vec::<String>::new(),
        "after an in-memory rename"
    );
    session.notify(
        "textDocument/didClose",
        json!({ "textDocument": { "uri": paint_uri } }),
    );
    assert_eq!(
        session.locations("textDocument/definition", public),
        ["kotlin/org/p/Paint.kt:8:14"],
        "after closing, the file is read from disk again"
    );

    assert_eq!(session.registrations.len(), 1, "one watcher registration");
    let glob = session.registrations[0]["registrations"][0]["registerOptions"]["watchers"][0]
        ["globPattern"]
        .as_str()
        .expect("string glob")
        .to_string();
    let extensions: Vec<&str> = glob
        .strip_prefix("**/*.{")
        .and_then(|rest| rest.strip_suffix('}'))
        .unwrap_or_else(|| panic!("unexpected glob {glob}"))
        .split(',')
        .collect();
    for extension in ["kt", "java", "c", "h", "cc", "cpp", "mm", "rs", "cs"] {
        assert!(extensions.contains(&extension), "{extension} not in {glob}");
    }

    let shutdown = session.request("shutdown", Value::Null);
    assert!(
        shutdown.get("error").is_none() && shutdown["result"].is_null(),
        "{shutdown}"
    );
    session.notify("exit", Value::Null);
    let status = session.wait_for_exit();
    assert!(status.success(), "exit status {status}");
}
