//! Workspace index: the endpoints of every supported file and a map from link keys to the
//! endpoints holding them.

use std::cell::LazyCell;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use ignore::{DirEntry, ParallelVisitor, ParallelVisitorBuilder, WalkBuilder, WalkState};

use crate::lang::{self, NameScope};
use crate::link;
use crate::model::{
    Endpoint, EndpointId, FileFacts, FileId, KeySpace, LanguageId, LinkKey, Role, Visibility,
};
use crate::text::LineIndex;

#[derive(Debug)]
pub(crate) struct IndexedFile {
    pub(crate) path: PathBuf,
    pub(crate) language: LanguageId,
    /// `Some` (possibly empty) for languages resolved by package, `None` otherwise.
    pub(crate) package: Option<String>,
    pub(crate) endpoints: Vec<Endpoint>,
    includes: Vec<PathBuf>,
    pub(crate) partial_types: Vec<(String, lsp_types::Range)>,
}

#[derive(Default)]
pub(crate) struct Index {
    /// FileId -> path (interned, never shrinks).
    paths: Vec<PathBuf>,
    ids: HashMap<PathBuf, FileId>,
    /// FileId -> file, `None` if removed.
    files: Vec<Option<IndexedFile>>,
    /// Files by (namespace group, package), sorted by path.
    namespaces: HashMap<(&'static str, String), Vec<FileId>>,
    /// Kept up to date by `insert` and `remove_id`.
    keys: KeyMap,
}

/// Endpoints by link key.
#[derive(Default)]
struct KeyMap {
    buckets: HashMap<KeySpace, HashMap<Box<str>, Bucket>>,
}

#[derive(Default)]
struct Bucket {
    imports: Vec<EndpointId>,
    exports: Vec<EndpointId>,
}

impl Bucket {
    fn role(&self, role: Role) -> &[EndpointId] {
        match role {
            Role::Import => &self.imports,
            Role::Export => &self.exports,
        }
    }
}

impl KeyMap {
    /// Adds the endpoints of file `file`.
    fn add(&mut self, file: FileId, endpoints: &[Endpoint]) {
        for (index, endpoint) in endpoints.iter().enumerate() {
            let id = EndpointId {
                file,
                index: index as u32,
            };
            for key in &endpoint.keys {
                let bucket = self
                    .buckets
                    .entry(key.space)
                    .or_default()
                    .entry(key.name.as_str().into())
                    .or_default();
                let ids = match endpoint.role {
                    Role::Import => &mut bucket.imports,
                    Role::Export => &mut bucket.exports,
                };
                // The same (space, name) from two connections is stored once per endpoint.
                if ids.last() != Some(&id) {
                    ids.push(id);
                }
            }
        }
    }

    /// Removes the endpoints of file `file`, as added with `add`, and the buckets left empty.
    fn remove(&mut self, file: FileId, endpoints: &[Endpoint]) {
        for endpoint in endpoints {
            for key in &endpoint.keys {
                let Some(names) = self.buckets.get_mut(&key.space) else {
                    continue;
                };
                let Some(bucket) = names.get_mut(key.name.as_str()) else {
                    continue;
                };
                let ids = match endpoint.role {
                    Role::Import => &mut bucket.imports,
                    Role::Export => &mut bucket.exports,
                };
                ids.retain(|id| id.file != file);
                if bucket.imports.is_empty() && bucket.exports.is_empty() {
                    names.remove(key.name.as_str());
                }
            }
        }
    }

    fn bucket(&self, space: KeySpace, name: &str) -> Option<&Bucket> {
        self.buckets.get(&space)?.get(name)
    }
}

impl Index {
    /// Indexes the supported files under `roots` (skipping what `.gitignore` and similar files
    /// exclude). Directories are walked, and files read and scanned, on worker threads; the
    /// results are inserted in path order, so the index does not depend on thread timing.
    pub(crate) fn scan(roots: &[PathBuf]) -> Self {
        let mut files = Vec::new();
        if let Some((first, rest)) = roots.split_first() {
            let mut walk = WalkBuilder::new(first);
            for root in rest {
                walk.add(root);
            }
            let scanned = Mutex::new(Vec::new());
            walk.build_parallel().visit(&mut FileScanner {
                scanned: &scanned,
                files: Vec::new(),
            });
            files = scanned.into_inner().unwrap_or_else(PoisonError::into_inner);
        }
        files.sort_unstable_by(|a: &IndexedFile, b| a.path.cmp(&b.path));
        let mut index = Self::default();
        for file in files {
            index.insert(file);
        }
        index
    }

    /// Indexes `source` as the contents of `path`; a path of no supported language is removed.
    pub(crate) fn update(&mut self, path: &Path, source: &str) {
        match index_file(path, source) {
            Some(file) => self.insert(file),
            None => self.remove(path),
        }
    }

    /// Adds `file`, replacing what was indexed for its path.
    fn insert(&mut self, file: IndexedFile) {
        let id = self.intern(&file.path);
        self.remove_id(id);
        self.keys.add(id, &file.endpoints);
        if let NameScope::Package { group } = lang::language(file.language).name_scope {
            let files = self
                .namespaces
                .entry((group, file.package.clone().unwrap_or_default()))
                .or_default();
            // `scan` inserts in path order, so this appends.
            let path = &self.paths[id.0 as usize];
            let at = files.partition_point(|other| self.paths[other.0 as usize] < *path);
            files.insert(at, id);
        }
        self.files[id.0 as usize] = Some(file);
    }

    pub(crate) fn remove(&mut self, path: &Path) {
        if let Some(&id) = self.ids.get(path) {
            self.remove_id(id);
        }
    }

    fn remove_id(&mut self, id: FileId) {
        let Some(file) = self.files[id.0 as usize].take() else {
            return;
        };
        self.keys.remove(id, &file.endpoints);
        if let NameScope::Package { group } = lang::language(file.language).name_scope {
            let key = (group, file.package.unwrap_or_default());
            if let Some(files) = self.namespaces.get_mut(&key) {
                files.retain(|other| *other != id);
                if files.is_empty() {
                    self.namespaces.remove(&key);
                }
            }
        }
    }

    fn intern(&mut self, path: &Path) -> FileId {
        if let Some(&id) = self.ids.get(path) {
            return id;
        }
        let id = FileId(u32::try_from(self.paths.len()).expect("fewer than 2^32 files"));
        self.paths.push(path.to_path_buf());
        self.ids.insert(path.to_path_buf(), id);
        self.files.push(None);
        id
    }

    /// Indexed files in unspecified order.
    pub(crate) fn files(&self) -> impl Iterator<Item = (FileId, &IndexedFile)> {
        self.files
            .iter()
            .enumerate()
            .filter_map(|(id, file)| Some((FileId(id as u32), file.as_ref()?)))
    }

    pub(crate) fn file(&self, id: FileId) -> Option<&IndexedFile> {
        self.files.get(id.0 as usize)?.as_ref()
    }

    pub(crate) fn file_id(&self, path: &Path) -> Option<FileId> {
        let id = *self.ids.get(path)?;
        self.file(id).map(|_| id)
    }

    pub(crate) fn endpoint(&self, id: EndpointId) -> &Endpoint {
        let file = self.file(id.file).expect("endpoint of an indexed file");
        &file.endpoints[id.index as usize]
    }

    /// Endpoints of the opposite role sharing at least one key, sorted by (path, index), deduped.
    pub(crate) fn counterparts(&self, id: EndpointId) -> Vec<EndpointId> {
        let endpoint = self.endpoint(id);
        let mut found = self.counterparts_of_keys(endpoint.role, &endpoint.keys);
        if endpoint.visibility == Visibility::FileLocal {
            found.retain(|other| other.file == id.file);
        }
        // Resolve includes against the live index so edits and removals take
        // effect without rescanning callers. A header helper shadows a global.
        found.retain(|&other| {
            let (import, export) = if endpoint.role == Role::Import {
                (id, other)
            } else {
                (other, id)
            };
            let Some(headers) = self.header_targets(import) else {
                return true;
            };
            if headers.is_empty() {
                self.endpoint(export).visibility != Visibility::Header
            } else {
                headers.contains(&export.file)
            }
        });
        found
    }

    fn header_targets(&self, import: EndpointId) -> Option<Vec<FileId>> {
        let endpoint = self.endpoint(import);
        let key = endpoint
            .keys
            .iter()
            .find(|key| key.space == KeySpace::HeaderC)?;
        let candidates = &self.keys.bucket(key.space, &key.name)?.exports;
        if candidates.is_empty() {
            return None;
        }
        let caller = self.file(import.file)?;
        let mut targets = Vec::new();
        for include in &caller.includes {
            // Prefer a file beside the caller. For compiler include directories,
            // accept a unique path suffix among definitions of this symbol.
            let mut relative = caller.path.parent()?.to_path_buf();
            for component in include.components() {
                if component == std::path::Component::ParentDir {
                    relative.pop();
                } else {
                    relative.push(component);
                }
            }
            if let Some(local) = self.file_id(&relative) {
                if candidates.iter().any(|id| id.file == local) {
                    targets.push(local);
                }
                continue;
            }
            let mut matching = candidates
                .iter()
                .map(|id| id.file)
                .filter(|&file| self.paths[file.0 as usize].ends_with(include));
            if let Some(first) = matching.next()
                && matching.all(|other| other == first)
            {
                targets.push(first);
            }
        }
        Some(targets)
    }

    /// Endpoints of the role opposite to `role` holding one of `keys`, sorted by (path, index),
    /// deduped.
    pub(crate) fn counterparts_of_keys(&self, role: Role, keys: &[LinkKey]) -> Vec<EndpointId> {
        let map = &self.keys;
        let mut found: Vec<EndpointId> = keys
            .iter()
            .filter_map(|key| map.bucket(key.space, &key.name))
            .flat_map(|bucket| bucket.role(role.opposite()).iter().copied())
            .collect();
        found.sort_by(|a, b| self.order(*a).cmp(&self.order(*b)));
        found.dedup();
        found
    }

    /// Whether some endpoint of role `role` has key (space, name).
    pub(crate) fn has_key(&self, role: Role, space: KeySpace, name: &str) -> bool {
        self.keys
            .bucket(space, name)
            .is_some_and(|bucket| !bucket.role(role).is_empty())
    }

    /// Files in namespace (group, package), sorted by path.
    pub(crate) fn namespace_files(&self, group: &'static str, package: &str) -> &[FileId] {
        self.namespaces
            .get(&(group, package.to_string()))
            .map_or(&[], Vec::as_slice)
    }

    /// Sort key for deterministic output: (path, index).
    pub(crate) fn order(&self, id: EndpointId) -> (&Path, u32) {
        (&self.paths[id.file.0 as usize], id.index)
    }
}

/// Scans `source` as the contents of `path` into the file's endpoints, or `None` if `path` is
/// of no supported language. Needs no index, so files can be scanned on any thread.
fn index_file(path: &Path, source: &str) -> Option<IndexedFile> {
    let language_id = lang::for_path(path)?;
    let language = lang::language(language_id);
    let scanned = (language.scan)(path, source);
    let package = match language.name_scope {
        NameScope::Package { .. } => Some(scanned.package.clone().unwrap_or_default()),
        NameScope::Symbol { .. } => scanned.package.clone(),
    };
    let facts = FileFacts {
        path,
        abi: language.abi,
        package: package.as_deref(),
        file_annotations: &scanned.file_annotations,
        has_includes: !scanned.includes.is_empty(),
    };
    // Most files have no items and need no line index.
    let lines = LazyCell::new(|| LineIndex::new(source));
    let endpoints = scanned
        .items
        .iter()
        .map(|item| {
            let keys = link::derive_keys(&facts, item);
            let key_ranges = item
                .string_spans
                .iter()
                .filter(|span| {
                    source
                        .get((*span).clone())
                        .is_some_and(|text| keys.iter().any(|key| key.name == text))
                })
                .map(|span| lines.range(span.start, span.end))
                .collect();
            Endpoint {
                role: item.role,
                name: item.name.clone(),
                name_range: lines.range(item.name_span.start, item.name_span.end),
                visibility: item.visibility,
                container: item
                    .containers
                    .last()
                    .map(|container| container.name.clone()),
                keys,
                key_ranges,
            }
        })
        .collect();
    Some(IndexedFile {
        path: path.to_path_buf(),
        language: language_id,
        includes: scanned.includes,
        package,
        endpoints,
        partial_types: scanned
            .partial_types
            .into_iter()
            .map(|(name, span)| (name, lines.range(span.start, span.end)))
            .collect(),
    })
}

/// The visitor of one walker thread: reads and scans the files it is given and hands its
/// results over when the walk ends (when it is dropped).
struct FileScanner<'a> {
    scanned: &'a Mutex<Vec<IndexedFile>>,
    files: Vec<IndexedFile>,
}

impl<'s> ParallelVisitorBuilder<'s> for FileScanner<'s> {
    fn build(&mut self) -> Box<dyn ParallelVisitor + 's> {
        Box::new(FileScanner {
            scanned: self.scanned,
            files: Vec::new(),
        })
    }
}

impl ParallelVisitor for FileScanner<'_> {
    fn visit(&mut self, entry: Result<DirEntry, ignore::Error>) -> WalkState {
        if let Ok(entry) = entry
            && entry.file_type().is_some_and(|kind| kind.is_file())
            && lang::for_path(entry.path()).is_some()
            && let Ok(source) = fs::read_to_string(entry.path())
        {
            self.files.extend(index_file(entry.path(), &source));
        }
        WalkState::Continue
    }
}

impl Drop for FileScanner<'_> {
    fn drop(&mut self) {
        let mut scanned = self.scanned.lock().unwrap_or_else(PoisonError::into_inner);
        scanned.append(&mut self.files);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAINT_KT: &str = "package org.p\n@ExternalSymbolName(\"org_p_Paint__1nMake\")\nprivate external fun Paint_nMake(): Long\nprivate external fun Paint_nOverloaded(x: Int)\n";
    const JVM_PAINT_CC: &str = "extern \"C\" JNIEXPORT jlong JNICALL Java_org_p_PaintKt_Paint_1nMake(JNIEnv*, jclass) { return 0; }\nJNIEXPORT void JNICALL Java_org_p_PaintKt_Paint_1nOverloaded__I(JNIEnv*, jclass, jint) {}\n";
    const NATIVE_PAINT_CC: &str = "SKIKO_EXPORT void* org_p_Paint__1nMake() { return nullptr; }\n";

    fn index() -> Index {
        let mut index = Index::default();
        index.update(Path::new("/p/Paint.kt"), PAINT_KT);
        index.update(Path::new("/p/jvm/Paint.cc"), JVM_PAINT_CC);
        index.update(Path::new("/p/native/Paint.cc"), NATIVE_PAINT_CC);
        index
    }

    /// The endpoint named `name` in `path`.
    fn endpoint(index: &Index, path: &str, name: &str) -> EndpointId {
        let file = index.file_id(Path::new(path)).expect(path);
        let position = index
            .file(file)
            .unwrap()
            .endpoints
            .iter()
            .position(|e| e.name == name);
        EndpointId {
            file,
            index: position.expect(name) as u32,
        }
    }

    fn paths(index: &Index, ids: &[EndpointId]) -> Vec<String> {
        ids.iter()
            .map(|id| index.order(*id).0.display().to_string())
            .collect()
    }

    /// (space, name) -> (sorted imports, sorted exports), without empty buckets.
    type Normalized = Vec<(KeySpace, String, Vec<EndpointId>, Vec<EndpointId>)>;

    fn normalized(map: &KeyMap) -> Normalized {
        let mut entries: Normalized = map
            .buckets
            .iter()
            .flat_map(|(space, names)| {
                names.iter().map(|(name, bucket)| {
                    let mut imports = bucket.imports.clone();
                    let mut exports = bucket.exports.clone();
                    imports.sort();
                    exports.sort();
                    (*space, name.to_string(), imports, exports)
                })
            })
            .filter(|(_, _, imports, exports)| !imports.is_empty() || !exports.is_empty())
            .collect();
        entries.sort();
        entries
    }

    /// The key map maintained on every update and removal equals one built from scratch,
    /// after random updates (original and edited texts, also under new paths) and removals of
    /// the fixture workspace's files.
    #[test]
    fn incremental_key_map_equals_a_rebuild() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workspace");
        let mut index = Index::scan(std::slice::from_ref(&root));
        let files: Vec<(PathBuf, String)> = index
            .files()
            .map(|(_, file)| file.path.clone())
            .map(|path| {
                let text = std::fs::read_to_string(&path).expect("fixture file");
                (path, text)
            })
            .collect();
        assert!(files.len() > 10, "fixture files: {}", files.len());
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut random = |bound: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % bound as u64) as usize
        };
        for step in 0..600 {
            let (path, text) = &files[random(files.len())];
            let copy = path.with_file_name(format!("copy{}_{}", random(3), {
                path.file_name().unwrap().to_string_lossy()
            }));
            let target = if random(4) == 0 { &copy } else { path };
            match random(4) {
                0 => index.remove(target),
                1 => index.update(target, text),
                _ => {
                    // Drop a random line, which removes or changes items and their keys.
                    let lines: Vec<&str> = text.lines().collect();
                    let dropped = random(lines.len().max(1));
                    let edited: Vec<&str> = lines
                        .iter()
                        .enumerate()
                        .filter(|(number, _)| *number != dropped)
                        .map(|(_, line)| *line)
                        .collect();
                    index.update(target, &edited.join("\n"));
                }
            }
            let mut rebuilt = KeyMap::default();
            for (id, file) in index.files() {
                rebuilt.add(id, &file.endpoints);
            }
            assert_eq!(normalized(&index.keys), normalized(&rebuilt), "step {step}");
            assert!(
                index
                    .keys
                    .buckets
                    .values()
                    .flat_map(HashMap::values)
                    .all(|bucket| !bucket.imports.is_empty() || !bucket.exports.is_empty()),
                "step {step}: empty bucket left"
            );
        }
    }

    /// Scanning on worker threads gives the index that updating file by file gives.
    #[test]
    fn parallel_scan_equals_serial_updates() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workspace");
        let scanned = Index::scan(std::slice::from_ref(&root));
        let mut serial = Index::default();
        for entry in WalkBuilder::new(&root).build().flatten() {
            if let Ok(source) = fs::read_to_string(entry.path()) {
                serial.update(entry.path(), &source);
            }
        }
        let describe = |index: &Index| {
            let mut files: Vec<String> = index
                .files()
                .map(|(id, file)| {
                    let links: Vec<Vec<String>> = (0..file.endpoints.len())
                        .map(|position| {
                            let endpoint = EndpointId {
                                file: id,
                                index: position as u32,
                            };
                            paths(index, &index.counterparts(endpoint))
                        })
                        .collect();
                    let namespace: Vec<String> =
                        match (&lang::language(file.language).name_scope, &file.package) {
                            (NameScope::Package { group }, Some(package)) => index
                                .namespace_files(group, package)
                                .iter()
                                .map(|other| index.file(*other).unwrap().path.display().to_string())
                                .collect(),
                            _ => Vec::new(),
                        };
                    format!("{file:?} {links:?} {namespace:?}")
                })
                .collect();
            files.sort();
            files
        };
        assert!(scanned.files().count() > 10);
        assert_eq!(describe(&scanned), describe(&serial));
    }

    #[test]
    fn direct_includes_scope_header_helpers_and_follow_edits() {
        let mut index = Index::default();
        let header = "static inline int pick(void) { return 1; }";
        let caller = "// #include \"api.h\"\nimport \"C\"\nfunc f() { C.pick() }";
        index.update(Path::new("/src/x.go"), caller);
        index.update(
            Path::new("/src/y.go"),
            "import \"C\"\nfunc g() { C.pick() }",
        );
        index.update(Path::new("/global.c"), "int pick(void) { return 2; }");
        index.update(Path::new("/lib/api.h"), header);
        let x = endpoint(&index, "/src/x.go", "pick");
        let y = endpoint(&index, "/src/y.go", "pick");
        let global = endpoint(&index, "/global.c", "pick");
        let helper = endpoint(&index, "/lib/api.h", "pick");
        assert_eq!(index.counterparts(x), [helper]);
        assert_eq!(index.counterparts(helper), [x]);
        assert_eq!(index.counterparts(global), [y]);
        index.update(Path::new("/other/api.h"), header);
        assert_eq!(index.counterparts(x), [global]);
        index.update(Path::new("/src/api.h"), header);
        assert_eq!(
            index.counterparts(x),
            [endpoint(&index, "/src/api.h", "pick")]
        );
        index.remove(Path::new("/src/api.h"));
        index.remove(Path::new("/other/api.h"));
        assert_eq!(index.counterparts(x), [helper]);
        index.update(
            Path::new("/src/x.go"),
            &caller.replace("api.h", "../lib/api.h"),
        );
        assert_eq!(index.counterparts(x), [helper]);
        index.update(Path::new("/src/x.go"), &caller.replace("api.h", "other.h"));
        assert!(index.counterparts(helper).is_empty());
    }

    #[test]
    fn preamble_helpers_are_scoped_to_their_file() {
        let mut index = Index::default();
        let source = "// static int wrap() { return 1; }\nimport \"C\"\nfunc f() { C.wrap() }";
        for path in ["/a.go", "/b.go"] {
            index.update(Path::new(path), source);
        }
        index.update(Path::new("/global.c"), "int wrap() { return 2; }");
        let helper = endpoint(&index, "/a.go", "wrap");
        let call = EndpointId {
            file: helper.file,
            index: 1,
        };
        assert_eq!(index.counterparts(helper), [call]);
        assert_eq!(index.counterparts(call), [helper]);
        let global = endpoint(&index, "/global.c", "wrap");
        assert!(index.counterparts(global).is_empty());
        index.update(Path::new("/a.go"), "import \"C\"\nfunc f() { C.wrap() }");
        assert_eq!(
            index.counterparts(global),
            [endpoint(&index, "/a.go", "wrap")]
        );
    }

    #[test]
    fn links_both_directions() {
        let index = index();
        let make = endpoint(&index, "/p/Paint.kt", "Paint_nMake");
        assert_eq!(
            paths(&index, &index.counterparts(make)),
            vec!["/p/jvm/Paint.cc", "/p/native/Paint.cc"]
        );
        let overloaded = endpoint(&index, "/p/Paint.kt", "Paint_nOverloaded");
        assert_eq!(
            paths(&index, &index.counterparts(overloaded)),
            vec!["/p/jvm/Paint.cc"]
        );
        for (path, name) in [
            ("/p/jvm/Paint.cc", "Java_org_p_PaintKt_Paint_1nMake"),
            ("/p/native/Paint.cc", "org_p_Paint__1nMake"),
            (
                "/p/jvm/Paint.cc",
                "Java_org_p_PaintKt_Paint_1nOverloaded__I",
            ),
        ] {
            let declarations = index.counterparts(endpoint(&index, path, name));
            assert_eq!(paths(&index, &declarations), vec!["/p/Paint.kt"], "{name}");
        }
        assert!(index.has_key(Role::Export, KeySpace::CSymbol, "org_p_Paint__1nMake"));
        assert!(!index.has_key(
            Role::Import,
            KeySpace::CSymbol,
            "Java_org_p_PaintKt_Paint_1nMake"
        ));
    }

    #[test]
    fn updates_and_removals_invalidate_keys() {
        let mut index = index();
        let native = endpoint(&index, "/p/native/Paint.cc", "org_p_Paint__1nMake");
        assert_eq!(index.counterparts(native).len(), 1);
        index.remove(Path::new("/p/Paint.kt"));
        assert!(index.counterparts(native).is_empty());
        assert_eq!(index.file_id(Path::new("/p/Paint.kt")), None);
        index.update(Path::new("/p/Paint.kt"), PAINT_KT);
        assert_eq!(index.counterparts(native).len(), 1);
        index.update(
            Path::new("/p/Paint.kt"),
            &PAINT_KT.replace("org_p_Paint", "other"),
        );
        assert!(index.counterparts(native).is_empty());
    }

    #[test]
    fn file_ids_are_reused_after_remove_and_re_add() {
        let mut index = index();
        let id = index.file_id(Path::new("/p/Paint.kt")).unwrap();
        index.remove(Path::new("/p/Paint.kt"));
        index.update(Path::new("/p/Other.kt"), PAINT_KT);
        index.update(Path::new("/p/Paint.kt"), PAINT_KT);
        assert_eq!(index.file_id(Path::new("/p/Paint.kt")), Some(id));
        assert_eq!(index.files().count(), 4);
        // A path of no supported language is removed instead of indexed.
        index.update(Path::new("/p/Paint.kt.orig"), PAINT_KT);
        assert_eq!(index.file_id(Path::new("/p/Paint.kt.orig")), None);
    }

    #[test]
    fn namespaces_group_files_by_package() {
        let mut index = index();
        index.update(Path::new("/q/B.kt"), "package org.p\n");
        index.update(Path::new("/q/A.java"), "package org.p;\nclass A {}\n");
        index.update(Path::new("/q/C.kt"), "class C\n");
        let names = |index: &Index, package: &str| -> Vec<String> {
            index
                .namespace_files("jvm", package)
                .iter()
                .map(|id| index.file(*id).unwrap().path.display().to_string())
                .collect()
        };
        assert_eq!(
            names(&index, "org.p"),
            vec!["/p/Paint.kt", "/q/A.java", "/q/B.kt"]
        );
        assert_eq!(names(&index, ""), vec!["/q/C.kt"]);
        assert_eq!(
            index
                .file(index.file_id(Path::new("/q/C.kt")).unwrap())
                .unwrap()
                .package
                .as_deref(),
            Some("")
        );
        assert_eq!(
            index
                .file(index.file_id(Path::new("/p/jvm/Paint.cc")).unwrap())
                .unwrap()
                .package,
            None
        );
        index.update(Path::new("/q/B.kt"), "package org.q\n");
        assert_eq!(names(&index, "org.p"), vec!["/p/Paint.kt", "/q/A.java"]);
        index.remove(Path::new("/q/C.kt"));
        assert!(names(&index, "").is_empty());
    }
}
