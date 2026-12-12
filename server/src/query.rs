//! The query engine: resolves the identifier under the cursor to endpoints (or to link keys),
//! and answers navigation requests with their counterparts on the other side of the language
//! boundary and the callers of declarations. It only knows roles, keys and the language
//! registry's name scopes, never a specific language or connection.

use std::borrow::Cow;
use std::cell::LazyCell;
use std::collections::{HashMap, HashSet};
use std::num::NonZero;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use lsp_types::{Location, Position, Range, Uri};

use crate::index::{Index, IndexedFile};
use crate::lang::{self, NameScope};
use crate::lex;
use crate::link;
use crate::model::{EndpointId, FileFacts, FileId, Item, Role, Span, Visibility};
use crate::text::LineIndex;
use crate::uri;

/// Where queries read source text from (from several threads at once).
pub(crate) trait Sources: Sync {
    /// Current text of `path`: the open document if any, else the file on disk.
    fn read(&self, path: &Path) -> Option<Cow<'_, str>>;
}

/// Go to Definition and Go to Implementation: the counterparts of what the cursor is on.
pub(crate) fn counterparts(
    index: &Index,
    sources: &dyn Sources,
    path: &Path,
    position: Position,
) -> Vec<Location> {
    let Some(resolution) = resolve(index, sources, path, position) else {
        return Vec::new();
    };
    counterpart_ids(index, &resolution)
        .into_iter()
        .filter_map(|id| location(index, id))
        .chain(implicit_locations(index, sources, &resolution))
        .collect()
}

/// Find All References: the counterparts, each followed by its callers if its language
/// searches callers. Declarations are never returned for themselves, so results the
/// language's own server finds are not repeated.
pub(crate) fn references(
    index: &Index,
    sources: &dyn Sources,
    path: &Path,
    position: Position,
) -> Vec<Location> {
    let Some(resolution) = resolve(index, sources, path, position) else {
        return Vec::new();
    };
    let ids = counterpart_ids(index, &resolution);
    // Counterparts often share a name (overloads) and so search the same files: read each file
    // once and emit each search only for the first counterpart that requested it.
    let mut files: Vec<FileSearches> = Vec::new();
    let mut file_slots: HashMap<FileId, usize> = HashMap::new();
    let plans: Vec<Vec<(usize, usize)>> = ids
        .iter()
        .map(|id| {
            caller_searches(index, *id)
                .into_iter()
                .filter_map(|search| {
                    let file_slot = *file_slots.entry(search.file).or_insert_with(|| {
                        files.push(FileSearches {
                            file: search.file,
                            searches: Vec::new(),
                        });
                        files.len() - 1
                    });
                    let searches = &mut files[file_slot].searches;
                    if searches.contains(&search) {
                        return None;
                    }
                    searches.push(search);
                    Some((file_slot, searches.len() - 1))
                })
                .collect()
        })
        .collect();
    let found = parallel_map(&files, |file| file.run(index, sources));
    let mut locations = Vec::new();
    let mut seen = HashSet::new();
    for (id, plan) in ids.iter().zip(&plans) {
        if seen.insert((id.file, index.endpoint(*id).name_range)) {
            locations.extend(location(index, *id));
        }
        for &(file_slot, search_slot) in plan {
            let Some(calls) = &found[file_slot] else {
                continue;
            };
            for &range in &calls.ranges[search_slot] {
                if seen.insert((files[file_slot].file, range)) {
                    locations.push(Location::new(calls.uri.clone(), range));
                }
            }
        }
    }
    locations.extend(implicit_locations(index, sources, &resolution));
    locations
}

fn implicit_locations(
    index: &Index,
    sources: &dyn Sources,
    resolution: &Resolution,
) -> Vec<Location> {
    let Resolution::Endpoints(ids) = resolution else {
        return Vec::new();
    };
    let mut locations = Vec::new();
    for &id in ids {
        let endpoint = index.endpoint(id);
        if endpoint.role != Role::Export || endpoint.visibility == Visibility::FileLocal {
            continue;
        }
        let Some(target) = index.file(id.file) else {
            continue;
        };
        let Some(imports) = lang::implicit_imports(target.language) else {
            continue;
        };
        let jobs: Vec<_> = index
            .files()
            .map(|(_, file)| file)
            .filter(|file| lang::language(file.language).name == imports.language)
            .collect();
        let found = parallel_map(&jobs, |file| {
            let source = sources.read(&file.path)?;
            if !lex::contains_word(&source, &endpoint.name) {
                return None;
            }
            let uri = uri::from_path(&file.path)?;
            let lines = LineIndex::new(&source);
            Some(
                (imports.find)(&source, &endpoint.name)
                    .into_iter()
                    .map(|span| Location::new(uri.clone(), lines.range(span.start, span.end)))
                    .collect::<Vec<_>>(),
            )
        });
        locations.extend(found.into_iter().flatten().flatten());
    }
    locations
}

/// What the identifier under the cursor stands for.
enum Resolution {
    /// Indexed endpoints, in resolution order.
    Endpoints(Vec<EndpointId>),
    /// Matches for an unindexed use of a global symbol.
    Targets(Vec<EndpointId>),
}

fn resolve(
    index: &Index,
    sources: &dyn Sources,
    path: &Path,
    position: Position,
) -> Option<Resolution> {
    let language = lang::language(lang::for_path(path)?);
    let source = sources.read(path)?;
    let offset = LineIndex::new(&source).offset(position)?;
    // A declaration or its symbol literal identifies an exact endpoint, even for
    // overloads and functions exported under another name.
    if let Some(file_id) = index.file_id(path) {
        let spelled: Vec<EndpointId> = index
            .file(file_id)
            .into_iter()
            .flat_map(|file| file.endpoints.iter().enumerate())
            .filter(|(_, endpoint)| {
                let contains = |range: &Range| range.start <= position && position <= range.end;
                contains(&endpoint.name_range) || endpoint.key_ranges.iter().any(contains)
            })
            .map(|(index, _)| EndpointId {
                file: file_id,
                index: index as u32,
            })
            .collect();
        if !spelled.is_empty() {
            return Some(Resolution::Endpoints(spelled));
        }
    }
    let name = (language.name_at)(&source, offset)?.name;
    let name = name.as_str();
    match language.name_scope {
        NameScope::Package { group } => {
            let file_id = index.file_id(path)?;
            let current = index.file(file_id)?;
            let named = |file_id, same_file: bool| {
                let file = index.file(file_id).into_iter();
                file.flat_map(move |file| {
                    file.endpoints
                        .iter()
                        .enumerate()
                        .filter(move |(_, endpoint)| {
                            if endpoint.name != name {
                                return false;
                            }
                            endpoint.visibility != Visibility::Private
                                || partial_scope(file, endpoint).map_or(same_file, |scope| {
                                    inside_partial(current, scope, position)
                                })
                        })
                        .map(move |(index, _)| EndpointId {
                            file: file_id,
                            index: index as u32,
                        })
                })
            };
            let same_file: Vec<EndpointId> = named(file_id, true).collect();
            if !same_file.is_empty() {
                return Some(Resolution::Endpoints(same_file));
            }
            let package = current.package.as_deref().unwrap_or("");
            // A call that the language's caller search would not attribute to a declaration
            // of another file (`stream.Read(…)` for a C# `Read` declared in `Sys`, whose callers
            // there write `Sys.Read(…)`) does not resolve to it, so Go to Definition and Find
            // All References agree.
            let at_cursor = |spans: Vec<Span>| {
                spans
                    .iter()
                    .any(|span| span.start <= offset && offset <= span.end)
            };
            let unqualified_call = language
                .find_calls
                .filter(|find_calls| at_cursor(find_calls(&source, name, None)));
            let attributed = |id: &EndpointId| {
                unqualified_call.is_none_or(|find_calls| {
                    let container = index.endpoint(*id).container.as_deref();
                    container.is_none() || at_cursor(find_calls(&source, name, container))
                })
            };
            let in_package = index
                .namespace_files(group, package)
                .iter()
                .flat_map(|&other| named(other, false))
                .filter(attributed)
                .collect();
            Some(Resolution::Endpoints(in_package))
        }
        NameScope::Symbol { role } => {
            let item = Item {
                role,
                name: name.to_string(),
                name_span: 0..0,
                visibility: Visibility::Public,
                annotations: Vec::new(),
                containers: Vec::new(),
                symbol: Some(name.to_string()),
                string_spans: Vec::new(),
            };
            let facts = FileFacts {
                path,
                abi: language.abi,
                package: None,
                file_annotations: &[],
                has_includes: false,
            };
            let keys = link::derive_keys(&facts, &item);
            let mut ids = index.counterparts_of_keys(role, &keys);
            // A global name can also be a call to a foreign export. Check the
            // same syntax used by the reverse search, only for matching exports.
            if role == Role::Export {
                for id in index.counterparts_of_keys(Role::Import, &keys) {
                    let file = index.file(id.file)?;
                    if let Some(imports) = lang::implicit_imports(file.language)
                        && imports.language == language.name
                        && (imports.find)(&source, name)
                            .iter()
                            .any(|span| span.start <= offset && offset <= span.end)
                    {
                        ids.push(id);
                    }
                }
            }
            Some(Resolution::Targets(ids))
        }
    }
}

/// The distinct counterparts of every resolved endpoint in resolution order, or of the
/// resolved keys (one sorted list).
fn counterpart_ids(index: &Index, resolution: &Resolution) -> Vec<EndpointId> {
    match resolution {
        Resolution::Endpoints(ids) => {
            let mut seen = HashSet::new();
            ids.iter()
                .flat_map(|id| index.counterparts(*id))
                .filter(|id| seen.insert(*id))
                .collect()
        }
        Resolution::Targets(ids) => ids.clone(),
    }
}

/// A private member can also be used inside other parts of its declaring type.
fn partial_scope<'a>(file: &'a IndexedFile, endpoint: &crate::model::Endpoint) -> Option<&'a str> {
    let container = endpoint.container.as_deref()?;
    file.partial_types
        .iter()
        .rev()
        .find(|(name, range)| {
            name.rsplit('.').next() == Some(container)
                && range.start <= endpoint.name_range.start
                && endpoint.name_range.end <= range.end
        })
        .map(|(name, _)| name.as_str())
}

fn inside_partial(file: &IndexedFile, scope: &str, position: Position) -> bool {
    file.partial_types
        .iter()
        .any(|(name, range)| name == scope && range.start <= position && position < range.end)
}

/// A search for the calls of `name` in one file, with the language's `find_calls`.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CallerSearch<'a> {
    file: FileId,
    name: &'a str,
    qualifier: Option<&'a str>,
    private_scope: Option<&'a str>,
}

/// The caller searches of one file.
struct FileSearches<'a> {
    file: FileId,
    searches: Vec<CallerSearch<'a>>,
}

/// The calls found in a file: its URI and, per search, the ranges of the calls.
struct FileCalls {
    uri: Uri,
    ranges: Vec<Vec<Range>>,
}

impl FileSearches<'_> {
    /// Reads the file once and runs its searches; `None` if no call is found. A file in which
    /// a name does not occur as a word contains no call of it and is not lexed for it.
    fn run(&self, index: &Index, sources: &dyn Sources) -> Option<FileCalls> {
        let file = index.file(self.file)?;
        let find_calls = lang::language(file.language).find_calls?;
        let source = sources.read(&file.path)?;
        let mut occurs: HashMap<&str, bool> = HashMap::new();
        let lines = LazyCell::new(|| LineIndex::new(&source));
        let ranges: Vec<Vec<Range>> = self
            .searches
            .iter()
            .map(|search| {
                let found = *occurs
                    .entry(search.name)
                    .or_insert_with(|| lex::contains_word(&source, search.name));
                if !found {
                    return Vec::new();
                }
                find_calls(&source, search.name, search.qualifier)
                    .into_iter()
                    .map(|span| lines.range(span.start, span.end))
                    .filter(|range| {
                        search
                            .private_scope
                            .is_none_or(|scope| inside_partial(file, scope, range.start))
                    })
                    .collect()
            })
            .collect();
        if ranges.iter().all(Vec::is_empty) {
            return None;
        }
        Some(FileCalls {
            uri: uri::from_path(&file.path)?,
            ranges,
        })
    }
}

/// Search the declaring file first, then visible files in path order. Private members
/// can cross file boundaries only within the same partial type.
fn caller_searches(index: &Index, id: EndpointId) -> Vec<CallerSearch<'_>> {
    let Some(file) = index.file(id.file) else {
        return Vec::new();
    };
    let endpoint = index.endpoint(id);
    let mut files = vec![id.file];
    let private_scope = if endpoint.visibility == Visibility::Private {
        partial_scope(file, endpoint)
    } else {
        None
    };
    if (endpoint.visibility != Visibility::Private || private_scope.is_some())
        && let NameScope::Package { group } = lang::language(file.language).name_scope
    {
        let package = file.package.as_deref().unwrap_or("");
        files.extend(
            index
                .namespace_files(group, package)
                .iter()
                .copied()
                .filter(|other| *other != id.file),
        );
    }
    files
        .into_iter()
        .filter(|file_id| {
            index.file(*file_id).is_some_and(|target| {
                lang::language(target.language).find_calls.is_some()
                    && private_scope.is_none_or(|scope| {
                        target.partial_types.iter().any(|(name, _)| name == scope)
                    })
            })
        })
        .map(|file_id| CallerSearch {
            file: file_id,
            name: &endpoint.name,
            private_scope,
            qualifier: if file_id == id.file && private_scope.is_none() {
                None
            } else {
                endpoint.container.as_deref()
            },
        })
        .collect()
}

/// Below this many jobs, threads cost more than they save.
const PARALLEL_JOBS: usize = 64;

/// `jobs.iter().map(f)`, run on up to `available_parallelism()` threads that take the next job
/// as they finish one, with the results in job order.
fn parallel_map<T: Sync, R: Send>(jobs: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = thread::available_parallelism()
        .map_or(1, NonZero::get)
        .min(jobs.len() / PARALLEL_JOBS + 1);
    if threads <= 1 {
        return jobs.iter().map(f).collect();
    }
    let next = AtomicUsize::new(0);
    let mut results: Vec<(usize, R)> = thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(job) = jobs.get(index) else {
                            return done;
                        };
                        done.push((index, f(job)));
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("a search thread panicked"))
            .collect()
    });
    results.sort_unstable_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

fn location(index: &Index, id: EndpointId) -> Option<Location> {
    let file = index.file(id.file)?;
    let range = index.endpoint(id).name_range;
    Some(Location::new(uri::from_path(&file.path)?, range))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;

    use super::*;

    const PAINT_KT: &str = "package org.p

@ExternalSymbolName(\"org_p_Paint__1nMake\")
private external fun Paint_nMake(): Long
private external fun Paint_nOverloaded(x: Int)
external fun Paint_nPublic()

fun usePaint(): Long {
    Paint_nPublic()
    Paint_nOverloaded(1)
    return Paint_nMake()
}
";
    const ANOTHER_KT: &str = "package org.p

fun another() = Paint_nPublic()
";
    const USER_KT: &str = "package org.p

fun user() {
    Paint_nMake()
    // Paint_nPublic()
    Paint_nPublic ()
    val s = \"${Paint_nPublic()}\"
}
";
    const OTHER_PACKAGE_KT: &str = "package org.q

fun other() = Paint_nPublic()
";
    const OUTER_JAVA: &str = "package org.p;

class Outer {
  native void draw(int x);
  void run() { draw(1); }
}
";
    const JVM_PAINT_CC: &str = "extern \"C\" JNIEXPORT jlong JNICALL Java_org_p_PaintKt_Paint_1nMake(JNIEnv*, jclass) { return 0; }
JNIEXPORT void JNICALL Java_org_p_PaintKt_Paint_1nOverloaded__I(JNIEnv*, jclass, jint) {}
JNIEXPORT void JNICALL Java_org_p_PaintKt_Paint_1nPublic(JNIEnv*, jclass) {}
JNIEXPORT void JNICALL Java_org_p_Outer_draw(JNIEnv*, jobject, jint) {}
static int helper() { return 0; }
";
    const NATIVE_PAINT_CC: &str = "SKIKO_EXPORT void* org_p_Paint__1nMake() { return nullptr; }
";

    /// Source files kept in memory, standing in for open documents and the disk.
    #[derive(Default)]
    struct Memory {
        files: HashMap<PathBuf, String>,
    }

    impl Sources for Memory {
        fn read(&self, path: &Path) -> Option<Cow<'_, str>> {
            self.files
                .get(path)
                .map(|text| Cow::Borrowed(text.as_str()))
        }
    }

    struct Workspace {
        index: Index,
        sources: Memory,
    }

    impl Workspace {
        fn new() -> Self {
            let mut workspace = Self {
                index: Index::default(),
                sources: Memory::default(),
            };
            for (path, text) in [
                ("/w/kotlin/org/p/Paint.kt", PAINT_KT),
                ("/w/kotlin/org/p/Another.kt", ANOTHER_KT),
                ("/w/kotlin/org/p/User.kt", USER_KT),
                ("/w/kotlin/org/q/Other.kt", OTHER_PACKAGE_KT),
                ("/w/java/org/p/Outer.java", OUTER_JAVA),
                ("/w/cpp/jvm/Paint.cc", JVM_PAINT_CC),
                ("/w/cpp/native/Paint.cc", NATIVE_PAINT_CC),
            ] {
                workspace.set(path, text);
            }
            workspace
        }

        fn set(&mut self, path: &str, text: &str) {
            self.index.update(Path::new(path), text);
            self.sources
                .files
                .insert(PathBuf::from(path), text.to_string());
        }

        /// Position `shift` bytes into the `occurrence`-th match of `needle` in `path`.
        fn at(&self, path: &str, needle: &str, occurrence: usize, shift: usize) -> Position {
            let text = &self.sources.files[Path::new(path)];
            let (offset, _) = text
                .match_indices(needle)
                .nth(occurrence)
                .unwrap_or_else(|| panic!("{needle:?} not found in {path}"));
            LineIndex::new(text).position(offset + shift)
        }

        fn counterparts(&self, path: &str, position: Position) -> Vec<String> {
            let locations = counterparts(&self.index, &self.sources, Path::new(path), position);
            strings(&locations)
        }

        fn references(&self, path: &str, position: Position) -> Vec<String> {
            let locations = references(&self.index, &self.sources, Path::new(path), position);
            strings(&locations)
        }
    }

    fn strings(locations: &[Location]) -> Vec<String> {
        locations
            .iter()
            .map(|location| {
                let path = uri::to_path(&location.uri).expect("file URI");
                let start = location.range.start;
                format!(
                    "{}:{}:{}",
                    path.display(),
                    start.line + 1,
                    start.character + 1
                )
            })
            .collect()
    }

    const PAINT: &str = "/w/kotlin/org/p/Paint.kt";
    const JVM_CC: &str = "/w/cpp/jvm/Paint.cc";
    const NATIVE_CC: &str = "/w/cpp/native/Paint.cc";

    #[test]
    fn kotlin_declaration_and_call_site_resolve_to_implementations() {
        let workspace = Workspace::new();
        let expected = vec![
            "/w/cpp/jvm/Paint.cc:1:36".to_string(),
            "/w/cpp/native/Paint.cc:1:20".to_string(),
        ];
        let declaration = workspace.at(PAINT, "Paint_nMake", 0, 2);
        assert_eq!(workspace.counterparts(PAINT, declaration), expected);
        let call = workspace.at(PAINT, "Paint_nMake()", 0, 0);
        assert_eq!(workspace.counterparts(PAINT, call), expected);
    }

    #[test]
    fn kotlin_references_are_the_implementations() {
        let workspace = Workspace::new();
        let position = workspace.at(PAINT, "Paint_nOverloaded", 0, 3);
        assert_eq!(
            workspace.references(PAINT, position),
            vec!["/w/cpp/jvm/Paint.cc:2:24"]
        );
    }

    #[test]
    fn c_functions_resolve_to_declarations() {
        let workspace = Workspace::new();
        for (path, needle, expected) in [
            (JVM_CC, "Java_org_p_PaintKt_Paint_1nMake", "Paint.kt:4:22"),
            (NATIVE_CC, "org_p_Paint__1nMake", "Paint.kt:4:22"),
            (JVM_CC, "Paint_1nOverloaded__I", "Paint.kt:5:22"),
            (JVM_CC, "Java_org_p_Outer_draw", "Outer.java:4:15"),
        ] {
            let position = workspace.at(path, needle, 0, 1);
            let found = workspace.counterparts(path, position);
            assert_eq!(found.len(), 1, "{needle}: {found:?}");
            assert!(found[0].ends_with(expected), "{needle}: {found:?}");
        }
    }

    #[test]
    fn c_references_are_declarations_and_callers() {
        let workspace = Workspace::new();
        let public = workspace.at(JVM_CC, "Java_org_p_PaintKt_Paint_1nPublic", 0, 0);
        assert_eq!(
            workspace.references(JVM_CC, public),
            vec![
                "/w/kotlin/org/p/Paint.kt:6:14",
                "/w/kotlin/org/p/Paint.kt:9:5",
                "/w/kotlin/org/p/Another.kt:3:17",
                "/w/kotlin/org/p/User.kt:6:5",
                "/w/kotlin/org/p/User.kt:7:16",
            ]
        );
        let private = workspace.at(JVM_CC, "Java_org_p_PaintKt_Paint_1nMake", 0, 0);
        assert_eq!(
            workspace.references(JVM_CC, private),
            vec![
                "/w/kotlin/org/p/Paint.kt:4:22",
                "/w/kotlin/org/p/Paint.kt:11:12",
            ]
        );
        let java = workspace.at(JVM_CC, "Java_org_p_Outer_draw", 0, 0);
        assert_eq!(
            workspace.references(JVM_CC, java),
            vec![
                "/w/java/org/p/Outer.java:4:15",
                "/w/java/org/p/Outer.java:5:16"
            ]
        );
    }

    #[test]
    fn unrelated_positions_and_files_resolve_to_nothing() {
        let workspace = Workspace::new();
        let helper = workspace.at(JVM_CC, "helper", 0, 0);
        assert!(workspace.counterparts(JVM_CC, helper).is_empty());
        assert!(workspace.references(JVM_CC, helper).is_empty());
        let whitespace = workspace.at(PAINT, "\n\nfun usePaint", 0, 1);
        assert!(workspace.counterparts(PAINT, whitespace).is_empty());
        assert!(
            workspace
                .counterparts("/w/unknown/Paint.kt", Position::new(3, 22))
                .is_empty()
        );
        assert!(
            workspace
                .counterparts("/w/notes.txt", Position::new(0, 0))
                .is_empty()
        );
    }

    #[test]
    fn cursor_at_the_end_of_an_identifier_resolves_it() {
        let workspace = Workspace::new();
        let name = "Java_org_p_PaintKt_Paint_1nMake";
        let end = workspace.at(JVM_CC, name, 0, name.len());
        assert_eq!(
            workspace.counterparts(JVM_CC, end),
            vec!["/w/kotlin/org/p/Paint.kt:4:22"]
        );
    }

    /// `@ExternalSymbolName` names an exact C symbol; JNI overload suffixes only apply to JNI
    /// names, so these two are linked in neither direction.
    #[test]
    fn external_symbol_names_do_not_match_jni_overloads() {
        let mut workspace = Workspace::new();
        let asym = "/w/kotlin/p/Asym.kt";
        let sym = "/w/cpp/Sym.cc";
        workspace.set(
            asym,
            "package p\n@ExternalSymbolName(\"Java_p_Sym_m\")\nexternal fun m(x: Int)\n",
        );
        workspace.set(
            sym,
            "JNIEXPORT void JNICALL Java_p_Sym_m__I(JNIEnv*, jclass, jint) {}\n",
        );
        let declaration = workspace.at(asym, "fun m", 0, 4);
        assert!(workspace.counterparts(asym, declaration).is_empty());
        let implementation = workspace.at(sym, "Java_p_Sym_m__I", 0, 0);
        assert!(workspace.counterparts(sym, implementation).is_empty());
        assert!(workspace.references(sym, implementation).is_empty());

        workspace.set(sym, "void Java_p_Sym_m(JNIEnv*, jclass, jint) {}\n");
        let exact = workspace.at(sym, "Java_p_Sym_m", 0, 0);
        assert_eq!(
            workspace.counterparts(sym, exact),
            vec!["/w/kotlin/p/Asym.kt:3:14"]
        );
        assert_eq!(
            workspace.counterparts(asym, declaration),
            vec!["/w/cpp/Sym.cc:1:6"]
        );
    }

    #[test]
    fn names_in_comments_strings_and_members_resolve_to_nothing() {
        let mut workspace = Workspace::new();
        let comment = workspace.at("/w/kotlin/org/p/User.kt", "// Paint_nPublic", 0, 4);
        assert!(
            workspace
                .counterparts("/w/kotlin/org/p/User.kt", comment)
                .is_empty()
        );
        let window = "/w/cpp/Window.cc";
        workspace.set(
            window,
            "// Java_org_p_Outer_draw\nconst char* s = \"Java_org_p_Outer_draw\";\n\
             void Window::Java_org_p_Outer_draw() { w.Java_org_p_Outer_draw(); }\n",
        );
        for occurrence in 0..4 {
            let position = workspace.at(window, "Java_org_p_Outer_draw", occurrence, 1);
            assert!(
                workspace.counterparts(window, position).is_empty(),
                "occurrence {occurrence}"
            );
        }
    }

    #[test]
    fn calls_in_string_templates_resolve() {
        let workspace = Workspace::new();
        let user = "/w/kotlin/org/p/User.kt";
        let call = workspace.at(user, "${Paint_nPublic", 0, 3);
        assert_eq!(
            workspace.counterparts(user, call),
            vec!["/w/cpp/jvm/Paint.cc:3:24"]
        );
    }

    #[test]
    fn strings_that_spell_a_key_resolve_to_their_declaration() {
        let mut workspace = Workspace::new();
        let esn = workspace.at(PAINT, "\"org_p_Paint__1nMake", 0, 5);
        assert_eq!(
            workspace.counterparts(PAINT, esn),
            vec![
                "/w/cpp/jvm/Paint.cc:1:36".to_string(),
                "/w/cpp/native/Paint.cc:1:20".to_string(),
            ]
        );
        let lib = "/w/rust/lib.rs";
        workspace.set(
            lib,
            "#[unsafe(export_name = \"org_p_Paint__1nMake\")]\npub extern \"C\" fn make() {}\n",
        );
        let export_name = workspace.at(lib, "org_p_Paint__1nMake", 0, 3);
        assert_eq!(
            workspace.counterparts(lib, export_name),
            vec!["/w/kotlin/org/p/Paint.kt:4:22"]
        );
        let native = "/w/cs/Native.cs";
        workspace.set(
            native,
            "class Native {\n  [DllImport(\"n\", EntryPoint = \"org_p_Paint__1nMake\")]\n  static extern long Make();\n}\n",
        );
        let entry_point = workspace.at(native, "org_p_Paint__1nMake", 0, 0);
        let found = workspace.counterparts(native, entry_point);
        assert!(
            found.contains(&"/w/rust/lib.rs:2:19".to_string()),
            "{found:?}"
        );
    }

    #[test]
    fn calls_in_other_files_resolve_as_their_callers_are_found() {
        let mut workspace = Workspace::new();
        let interop = "/w/cs/Interop.cs";
        let user = "/w/cs/User.cs";
        let read_c = "/w/cpp/read.c";
        workspace.set(
            interop,
            "static partial class Sys {\n  [DllImport(\"n\")] internal static extern int Read(int fd);\n}\n",
        );
        workspace.set(read_c, "int Read(int fd) { return fd; }\n");
        workspace.set(
            user,
            "class User {\n  void M() { stream.Read(b); Interop.Sys.Read(1); Read(2); }\n}\n\
             static partial class Sys {\n  static int P() => Read(3);\n}\n",
        );
        let implementation = vec!["/w/cpp/read.c:1:5".to_string()];
        for (needle, expected) in [
            ("stream.Read", Vec::new()),
            ("Sys.Read(1)", implementation.clone()),
            ("Read(2)", Vec::new()),
            ("Read(3)", implementation.clone()),
        ] {
            let shift = needle.find("Read").unwrap() + 1;
            let position = workspace.at(user, needle, 0, shift);
            assert_eq!(workspace.counterparts(user, position), expected, "{needle}");
        }
        let c = workspace.at(read_c, "Read", 0, 0);
        assert_eq!(
            workspace.references(read_c, c),
            vec![
                "/w/cs/Interop.cs:2:47",
                "/w/cs/User.cs:2:42",
                "/w/cs/User.cs:5:21",
            ]
        );
    }

    #[test]
    fn definitions_use_the_declared_symbol() {
        let mut workspace = Workspace::new();
        let cs = "/w/Native.cs";
        let lib = "/w/lib.rs";
        workspace.set(
            cs,
            r#"class N {
    [DllImport("n", EntryPoint="first")] static extern void Run();
    [DllImport("n", EntryPoint="second")] static extern void Run(int x);
}"#,
        );
        workspace.set(
            lib,
            r#"#[unsafe(export_name="first")] fn local() {}
#[no_mangle] fn second() {}
fn first() {}"#,
        );
        for (i, name, export, import) in [
            (0, "local", "/w/lib.rs:1:35", "/w/Native.cs:2:61"),
            (1, "second", "/w/lib.rs:2:17", "/w/Native.cs:3:62"),
        ] {
            let from = workspace.at(cs, "Run", i, 3);
            let to = workspace.at(lib, name, 0, 1);
            assert_eq!(workspace.counterparts(cs, from), [export]);
            assert_eq!(workspace.counterparts(lib, to), [import]);
        }
        assert!(
            workspace
                .counterparts(lib, workspace.at(lib, "fn first", 0, 4))
                .is_empty()
        );
    }

    #[test]
    fn private_calls_stay_inside_the_same_partial_type() {
        let mut workspace = Workspace::new();
        let decl = "/w/Native.cs";
        let user = "/w/Other.cs";
        let c = "/w/read.c";
        workspace.set(
            decl,
            r#"namespace A;
partial class Sys {
    [DllImport("n")] private static extern int Read();
}"#,
        );
        workspace.set(
            user,
            r#"namespace A {
    partial class Sys {
        int F() => Read();
        string G() => $"{Read()} {stream.Read()}";
    }
    class Other { int H() => Sys.Read(); }
}
namespace B { partial class Sys { int F() => Read(); } }"#,
        );
        workspace.set(c, "int Read() { return 1; }");
        for i in 0..5 {
            let found = workspace.counterparts(user, workspace.at(user, "Read", i, 1));
            if i < 2 {
                assert_eq!(found, ["/w/read.c:1:5"]);
            } else {
                assert!(found.is_empty(), "{i}: {found:?}");
            }
        }
        assert_eq!(
            workspace.references(c, workspace.at(c, "Read", 0, 1)),
            ["/w/Native.cs:3:48", "/w/Other.cs:3:20", "/w/Other.cs:4:26"]
        );
    }

    #[test]
    fn overloads_share_results_without_repeating_locations() {
        let mut workspace = Workspace::new();
        let over = "/w/java/org/p/Over.java";
        let c = "/w/cpp/jvm/Over.cc";
        workspace.set(
            over,
            "package org.p;\n\nclass Over {\n  native void fill(int x);\n  native void fill(long x);\n  void run() { fill(1); }\n}\n",
        );
        workspace.set(
            c,
            "JNIEXPORT void JNICALL Java_org_p_Over_fill(JNIEnv*, jobject, jint) {}\n",
        );
        assert_eq!(
            workspace
                .counterparts(over, workspace.at(over, "fill(1)", 0, 2))
                .len(),
            1
        );
        let position = workspace.at(c, "Java_org_p_Over_fill", 0, 0);
        assert_eq!(
            workspace.references(c, position),
            vec![
                "/w/java/org/p/Over.java:4:15",
                "/w/java/org/p/Over.java:5:15",
                "/w/java/org/p/Over.java:6:16",
            ]
        );
    }

    #[test]
    fn parallel_map_keeps_the_job_order() {
        for count in [0, 1, PARALLEL_JOBS, 10 * PARALLEL_JOBS + 3] {
            let jobs: Vec<usize> = (0..count).collect();
            let doubled = parallel_map(&jobs, |job| job * 2);
            assert_eq!(doubled, (0..count).map(|job| job * 2).collect::<Vec<_>>());
        }
    }

    #[test]
    fn in_memory_edits_change_results() {
        let mut workspace = Workspace::new();
        let position = workspace.at(JVM_CC, "Java_org_p_PaintKt_Paint_1nPublic", 0, 0);
        assert_eq!(workspace.counterparts(JVM_CC, position).len(), 1);
        workspace.set(PAINT, &PAINT_KT.replace("Paint_nPublic", "renamed"));
        assert!(workspace.counterparts(JVM_CC, position).is_empty());
        workspace.set(PAINT, PAINT_KT);
        assert_eq!(workspace.counterparts(JVM_CC, position).len(), 1);
    }
}
