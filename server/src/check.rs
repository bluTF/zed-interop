//! `interop-ls check <dir>`: reports how many endpoints of each connection were linked.
//! `interop-ls dump <dir>`: lists every indexed endpoint with its link keys and link count.
//!
//! Both are generic: languages come from `lang::LANGUAGES`, report lines from the `Stat`s of
//! `link::CONNECTIONS`. A report shows only what the project uses: the lines of connections
//! some endpoint holds a key via, and of those, the ratios that count at least one endpoint.

use std::io::{self, Write};
use std::path::Path;
use std::time::Instant;

use crate::index::Index;
use crate::lang::{self, LANGUAGES};
use crate::link::{CONNECTIONS, Stat};
use crate::model::{ConnectionId, EndpointId, LinkKey, Role, Visibility};

const LISTED_UNMATCHED: usize = 50;

pub(crate) fn run(root: &Path, out: &mut dyn Write) -> io::Result<()> {
    let started = Instant::now();
    let index = Index::scan(&[root.to_path_buf()]);
    let elapsed = started.elapsed();

    let mut file_counts = vec![0usize; LANGUAGES.len()];
    let mut endpoints = Vec::new();
    for (file_id, file) in index.files() {
        file_counts[usize::from(file.language.0)] += 1;
        endpoints.extend((0..file.endpoints.len()).map(|index| EndpointId {
            file: file_id,
            index: index as u32,
        }));
    }
    endpoints.sort_by(|a, b| index.order(*a).cmp(&index.order(*b)));

    let files = if file_counts.iter().sum::<usize>() == 1 {
        "file"
    } else {
        "files"
    };
    writeln!(
        out,
        "Indexed {} {files} in {elapsed:.0?}.",
        file_count_list(&file_counts)
    )?;
    writeln!(out)?;

    let stats: Vec<(ConnectionId, &Stat)> = CONNECTIONS
        .iter()
        .enumerate()
        .filter(|(connection, _)| {
            let id = ConnectionId(*connection as u8);
            endpoints
                .iter()
                .any(|endpoint| has_key_via(&index.endpoint(*endpoint).keys, id))
        })
        .flat_map(|(connection, entry)| {
            let id = ConnectionId(connection as u8);
            entry.report.iter().map(move |stat| (id, stat))
        })
        .collect();
    let import_side = |stat: &Stat| {
        matches!(
            stat,
            Stat::Calls { .. } | Stat::Imports { .. } | Stat::ImportKeys { .. }
        )
    };
    let ordered: Vec<(ConnectionId, &Stat)> = stats
        .iter()
        .filter(|(_, stat)| import_side(stat))
        .chain(stats.iter().filter(|(_, stat)| !import_side(stat)))
        .copied()
        .collect();

    let mut unmatched_lists = Vec::new();
    let mut printed = false;
    for (via, stat) in ordered {
        match *stat {
            Stat::Calls {
                language,
                label,
                unmatched,
                external,
                exports,
                is_external,
            } => {
                let mut total = 0;
                let mut unlinked = Vec::new();
                let mut export_count = 0;
                let mut outside = std::collections::BTreeMap::new();
                for &id in &endpoints {
                    let endpoint = index.endpoint(id);
                    if !has_key_via(&endpoint.keys, via)
                        || !index
                            .file(id.file)
                            .is_some_and(|file| lang::language(file.language).name == language)
                    {
                        continue;
                    }
                    if endpoint.role == Role::Export {
                        // Only explicitly named exports carry a directive range.
                        if !endpoint.key_ranges.is_empty() {
                            export_count += 1;
                        }
                        continue;
                    }
                    if index.counterparts(id).is_empty() {
                        if is_external(&endpoint.name) {
                            *outside.entry(&endpoint.name).or_insert(0usize) += 1;
                            continue;
                        }
                        unlinked.push((id, endpoint.name.clone()));
                    }
                    total += 1;
                }
                printed |= print_ratio(out, label, total, unlinked.len())?;
                if !outside.is_empty() {
                    let count = outside.values().sum::<usize>();
                    let names = outside
                        .iter()
                        .map(|(name, n)| format!("{name} ({n})"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    writeln!(out, "{external}: {count} — {names}")?;
                    printed = true;
                }
                if export_count > 0 {
                    writeln!(out, "{exports}: {export_count}")?;
                    printed = true;
                }
                unmatched_lists.push((unmatched, unlinked));
            }
            Stat::Imports { label, unmatched } | Stat::Exports { label, unmatched } => {
                let role = if matches!(stat, Stat::Imports { .. }) {
                    Role::Import
                } else {
                    Role::Export
                };
                let population: Vec<EndpointId> = endpoints
                    .iter()
                    .copied()
                    .filter(|id| {
                        let endpoint = index.endpoint(*id);
                        endpoint.role == role && has_key_via(&endpoint.keys, via)
                    })
                    .collect();
                let unlinked: Vec<(EndpointId, String)> = population
                    .iter()
                    .filter(|id| index.counterparts(**id).is_empty())
                    .map(|id| (*id, index.endpoint(*id).name.clone()))
                    .collect();
                printed |= print_ratio(out, label, population.len(), unlinked.len())?;
                unmatched_lists.push((unmatched, unlinked));
            }
            Stat::ImportKeys { label, unmatched } => {
                let mut total = 0;
                let mut unlinked = Vec::new();
                for id in &endpoints {
                    let endpoint = index.endpoint(*id);
                    if endpoint.role != Role::Import {
                        continue;
                    }
                    let keys: Vec<&LinkKey> =
                        endpoint.keys.iter().filter(|key| key.via == via).collect();
                    let Some(first) = keys.first() else {
                        continue;
                    };
                    total += 1;
                    let linked = keys
                        .iter()
                        .any(|key| index.has_key(Role::Export, key.space, &key.name));
                    if !linked {
                        unlinked.push((*id, first.name.clone()));
                    }
                }
                printed |= print_ratio(out, label, total, unlinked.len())?;
                unmatched_lists.push((unmatched, unlinked));
            }
            Stat::LinkedExports { label } => {
                let count = endpoints
                    .iter()
                    .filter(|id| {
                        index.endpoint(**id).role == Role::Export && linked_via(&index, **id, via)
                    })
                    .count();
                writeln!(out, "{label}: {count}")?;
                printed = true;
            }
        }
    }
    if !printed {
        writeln!(
            out,
            "No cross-language declarations or implementations found."
        )?;
    }

    for (label, unlinked) in unmatched_lists {
        print_unmatched(out, &index, root, label, &unlinked)?;
    }
    Ok(())
}

/// Prints every indexed file and its endpoints with their link keys and number of
/// counterparts, as a stable, line-based oracle for comparing behavior between versions.
pub(crate) fn dump(root: &Path, out: &mut dyn Write) -> io::Result<()> {
    let index = Index::scan(&[root.to_path_buf()]);
    let mut files: Vec<_> = index.files().collect();
    files.sort_by(|(_, a), (_, b)| a.path.cmp(&b.path));
    for (file_id, file) in files {
        let relative = relative(root, &file.path);
        let language = lang::language(file.language).name;
        writeln!(out, "file\t{relative}\t{language}")?;
        for (position, endpoint) in file.endpoints.iter().enumerate() {
            let id = EndpointId {
                file: file_id,
                index: position as u32,
            };
            let mut keys: Vec<&str> = endpoint.keys.iter().map(|key| key.name.as_str()).collect();
            keys.sort_unstable();
            keys.dedup();
            writeln!(
                out,
                "item\t{}:{}:{}\t{}\t{}\t{}\tkeys={}\tlinks={}",
                relative,
                endpoint.name_range.start.line + 1,
                endpoint.name_range.start.character + 1,
                match endpoint.role {
                    Role::Import => "import",
                    Role::Export => "export",
                },
                endpoint.name,
                match endpoint.visibility {
                    Visibility::Public => "public",
                    Visibility::Private => "private",
                    Visibility::FileLocal => "file-local",
                    Visibility::Header => "header",
                },
                keys.join(","),
                index.counterparts(id).len(),
            )?;
        }
    }
    Ok(())
}

fn has_key_via(keys: &[LinkKey], via: ConnectionId) -> bool {
    keys.iter().any(|key| key.via == via)
}

/// Whether export `id` has a counterpart (import) that holds a shared key via `via`.
fn linked_via(index: &Index, id: EndpointId, via: ConnectionId) -> bool {
    let keys = &index.endpoint(id).keys;
    index.counterparts(id).into_iter().any(|counterpart| {
        index.endpoint(counterpart).keys.iter().any(|theirs| {
            theirs.via == via
                && keys
                    .iter()
                    .any(|ours| ours.space == theirs.space && ours.name == theirs.name)
        })
    })
}

/// `271 C/C++, 1 Java and 663 Kotlin`, in registry order; languages without files are omitted
/// (`0` if there are none at all).
fn file_count_list(counts: &[usize]) -> String {
    let parts: Vec<String> = LANGUAGES
        .iter()
        .zip(counts)
        .filter(|(_, count)| **count > 0)
        .map(|(language, count)| format!("{count} {}", language.name))
        .collect();
    match parts.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        Some((last, _)) => last.clone(),
        None => "0".to_string(),
    }
}

/// Prints `label: linked/total (percent)`, unless there is nothing to count. Returns whether
/// it printed.
fn print_ratio(
    out: &mut dyn Write,
    label: &str,
    total: usize,
    unlinked: usize,
) -> io::Result<bool> {
    if total == 0 {
        return Ok(false);
    }
    let linked = total - unlinked;
    let percent = linked as f64 * 100.0 / total as f64;
    writeln!(out, "{label}: {linked}/{total} ({percent:.1}%)")?;
    Ok(true)
}

fn print_unmatched(
    out: &mut dyn Write,
    index: &Index,
    root: &Path,
    label: &str,
    unlinked: &[(EndpointId, String)],
) -> io::Result<()> {
    if unlinked.is_empty() {
        return Ok(());
    }
    writeln!(
        out,
        "\n{label} ({}, first {}):",
        unlinked.len(),
        LISTED_UNMATCHED.min(unlinked.len())
    )?;
    for (id, name) in unlinked.iter().take(LISTED_UNMATCHED) {
        let (path, _) = index.order(*id);
        let line = index.endpoint(*id).name_range.start.line;
        writeln!(out, "  {}:{}  {name}", relative(root, path), line + 1)?;
    }
    Ok(())
}

/// Returns `path` relative to `root`, with `/` separators on every platform.
fn relative(root: &Path, path: &Path) -> String {
    let path = path.strip_prefix(root).unwrap_or(path);
    let parts: Vec<_> = path.iter().map(|part| part.to_string_lossy()).collect();
    parts.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_count_list_omits_languages_without_files() {
        let name = |index: usize| LANGUAGES[index].name;
        assert_eq!(file_count_list(&vec![0; LANGUAGES.len()]), "0");
        let mut counts = vec![0; LANGUAGES.len()];
        counts[1] = 4;
        assert_eq!(file_count_list(&counts), format!("4 {}", name(1)));
        counts[0] = 2;
        counts[2] = 1;
        assert_eq!(
            file_count_list(&counts),
            format!("2 {}, 4 {} and 1 {}", name(0), name(1), name(2))
        );
        counts[1] = 0;
        assert_eq!(
            file_count_list(&counts),
            format!("2 {} and 1 {}", name(0), name(2))
        );
    }
}
