//! The language server loop: keeps the index current and answers navigation requests.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use lsp_server::{Connection, ErrorCode, Message, Notification, Request, RequestId, Response};
use lsp_types::notification::{
    DidChangeTextDocument, DidChangeWatchedFiles, DidCloseTextDocument, DidOpenTextDocument,
    Notification as _,
};
use lsp_types::request::{
    GotoDefinition, GotoImplementation, References, RegisterCapability, Request as _,
};
use lsp_types::{
    DidChangeTextDocumentParams, DidChangeWatchedFilesParams,
    DidChangeWatchedFilesRegistrationOptions, DidCloseTextDocumentParams,
    DidOpenTextDocumentParams, FileChangeType, FileSystemWatcher, GlobPattern,
    GotoDefinitionParams, ImplementationProviderCapability, InitializeParams, InitializeResult,
    Location, OneOf, Position, ReferenceParams, Registration, RegistrationParams,
    ServerCapabilities, ServerInfo, TextDocumentPositionParams, TextDocumentSyncCapability,
    TextDocumentSyncKind, Uri,
};

use crate::index::Index;
use crate::lang;
use crate::query::{self, Sources};
use crate::uri;

pub(crate) type DynError = Box<dyn Error + Send + Sync>;

pub(crate) fn run() -> Result<(), DynError> {
    let (connection, io_threads) = Connection::stdio();
    let (initialize_id, initialize_params) = connection.initialize_start()?;
    let params: InitializeParams = serde_json::from_value(initialize_params)?;

    let roots = workspace_roots(&params);
    let index = Index::scan(&roots);
    let result = InitializeResult {
        capabilities: capabilities(),
        server_info: Some(ServerInfo {
            name: env!("CARGO_PKG_NAME").to_string(),
            version: Some(env!("CARGO_PKG_VERSION").to_string()),
        }),
    };
    connection.initialize_finish(initialize_id, serde_json::to_value(result)?)?;

    let mut server = Server {
        connection,
        roots,
        index,
        documents: Documents::default(),
    };
    if supports_watcher_registration(&params) {
        server.register_file_watchers()?;
    }
    server.run()?;
    // The writer thread stops once the connection's sender is dropped.
    drop(server);
    io_threads.join()?;
    Ok(())
}

struct Server {
    connection: Connection,
    roots: Vec<PathBuf>,
    index: Index,
    documents: Documents,
}

/// A query answering a text document position request.
type Query = fn(&Index, &dyn Sources, &Path, Position) -> Vec<Location>;

/// Documents open in the editor, whose contents shadow the files on disk.
#[derive(Default)]
struct Documents {
    open: HashMap<PathBuf, String>,
}

impl Sources for Documents {
    fn read(&self, path: &Path) -> Option<Cow<'_, str>> {
        match self.open.get(path) {
            Some(text) => Some(Cow::Borrowed(text)),
            None => fs::read_to_string(path).ok().map(Cow::Owned),
        }
    }
}

impl Server {
    fn run(&mut self) -> Result<(), DynError> {
        while let Ok(message) = self.connection.receiver.recv() {
            match message {
                Message::Request(request) => {
                    if self.connection.handle_shutdown(&request)? {
                        return Ok(());
                    }
                    self.handle_request(request)?;
                }
                Message::Notification(notification) => self.handle_notification(notification),
                Message::Response(_) => {}
            }
        }
        Ok(())
    }

    fn handle_request(&mut self, request: Request) -> Result<(), DynError> {
        let locations = match request.method.as_str() {
            GotoDefinition::METHOD | GotoImplementation::METHOD => serde_json::from_value::<
                GotoDefinitionParams,
            >(request.params)
            .map(|params| self.query(&params.text_document_position_params, query::counterparts)),
            References::METHOD => serde_json::from_value::<ReferenceParams>(request.params)
                .map(|params| self.query(&params.text_document_position, query::references)),
            _ => {
                let message = format!("unsupported request {}", request.method);
                return self.respond(Response::new_err(
                    request.id,
                    ErrorCode::MethodNotFound as i32,
                    message,
                ));
            }
        };
        let response = match locations {
            Ok(locations) if locations.is_empty() => {
                Response::new_ok(request.id, serde_json::Value::Null)
            }
            Ok(locations) => Response::new_ok(request.id, locations),
            Err(error) => Response::new_err(
                request.id,
                ErrorCode::InvalidParams as i32,
                error.to_string(),
            ),
        };
        self.respond(response)
    }

    fn handle_notification(&mut self, notification: Notification) {
        match notification.method.as_str() {
            DidOpenTextDocument::METHOD => {
                if let Ok(params) =
                    serde_json::from_value::<DidOpenTextDocumentParams>(notification.params)
                {
                    self.document_changed(&params.text_document.uri, params.text_document.text);
                }
            }
            DidChangeTextDocument::METHOD => {
                if let Ok(mut params) =
                    serde_json::from_value::<DidChangeTextDocumentParams>(notification.params)
                    && let Some(change) = params.content_changes.pop()
                {
                    self.document_changed(&params.text_document.uri, change.text);
                }
            }
            DidCloseTextDocument::METHOD => {
                if let Ok(params) =
                    serde_json::from_value::<DidCloseTextDocumentParams>(notification.params)
                    && let Some(path) = uri::to_path(&params.text_document.uri)
                {
                    self.documents.open.remove(&path);
                    self.reload_from_disk(HashSet::from([path]));
                }
            }
            DidChangeWatchedFiles::METHOD => {
                if let Ok(params) =
                    serde_json::from_value::<DidChangeWatchedFilesParams>(notification.params)
                {
                    let mut reload = HashSet::new();
                    for change in params.changes {
                        let Some(path) = uri::to_path(&change.uri) else {
                            continue;
                        };
                        if self.documents.open.contains_key(&path) {
                            continue;
                        }
                        if change.typ == FileChangeType::DELETED {
                            reload.remove(&path);
                            self.index.remove(&path);
                        } else {
                            reload.insert(path);
                        }
                    }
                    self.reload_from_disk(reload);
                }
            }
            _ => {}
        }
    }

    fn query(&mut self, position: &TextDocumentPositionParams, query: Query) -> Vec<Location> {
        let Some(path) = uri::to_path(&position.text_document.uri) else {
            return Vec::new();
        };
        query(&self.index, &self.documents, &path, position.position)
    }

    fn document_changed(&mut self, uri: &Uri, text: String) {
        let Some(path) = uri::to_path(uri) else {
            return;
        };
        self.index.update(&path, &text);
        self.documents.open.insert(path, text);
    }

    /// Reapply the startup walk's ignore rules, visiting only ancestors of changed paths.
    /// Batch watcher events so shared directories are walked once.
    fn reload_from_disk(&mut self, paths: HashSet<PathBuf>) {
        for path in &paths {
            self.index.remove(path);
        }
        let parents: HashSet<PathBuf> = paths
            .iter()
            .flat_map(|path| path.ancestors().skip(1).map(Path::to_owned))
            .collect();
        let mut roots = self.roots.iter().filter(|root| parents.contains(*root));
        let Some(first) = roots.next() else { return };
        let mut builder = ignore::WalkBuilder::new(first);
        for root in roots {
            builder.add(root);
        }
        builder.filter_entry(move |entry| {
            if entry.file_type().is_some_and(|kind| kind.is_dir()) {
                parents.contains(entry.path())
            } else {
                paths.contains(entry.path())
            }
        });
        for entry in builder.build().flatten() {
            if entry.file_type().is_some_and(|kind| kind.is_file())
                && let Ok(source) = fs::read_to_string(entry.path())
            {
                self.index.update(entry.path(), &source);
            }
        }
    }

    fn register_file_watchers(&self) -> Result<(), DynError> {
        let options = DidChangeWatchedFilesRegistrationOptions {
            watchers: vec![FileSystemWatcher {
                glob_pattern: GlobPattern::String(lang::watch_glob()),
                kind: None,
            }],
        };
        let params = RegistrationParams {
            registrations: vec![Registration {
                id: "interop-watched-files".to_string(),
                method: DidChangeWatchedFiles::METHOD.to_string(),
                register_options: Some(serde_json::to_value(options)?),
            }],
        };
        let request = Request::new(
            RequestId::from("interop-register-watchers".to_string()),
            RegisterCapability::METHOD.to_string(),
            params,
        );
        self.connection.sender.send(Message::Request(request))?;
        Ok(())
    }

    fn respond(&self, response: Response) -> Result<(), DynError> {
        self.connection.sender.send(Message::Response(response))?;
        Ok(())
    }
}

fn capabilities() -> ServerCapabilities {
    ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Kind(TextDocumentSyncKind::FULL)),
        definition_provider: Some(OneOf::Left(true)),
        implementation_provider: Some(ImplementationProviderCapability::Simple(true)),
        references_provider: Some(OneOf::Left(true)),
        ..ServerCapabilities::default()
    }
}

fn workspace_roots(params: &InitializeParams) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = params
        .workspace_folders
        .iter()
        .flatten()
        .filter_map(|folder| uri::to_path(&folder.uri))
        .collect();
    #[allow(deprecated)]
    if roots.is_empty()
        && let Some(root) = params.root_uri.as_ref().and_then(uri::to_path)
    {
        roots.push(root);
    }
    roots.sort();
    let mut outermost: Vec<PathBuf> = Vec::new();
    for root in roots {
        if !outermost.iter().any(|outer| root.starts_with(outer)) {
            outermost.push(root);
        }
    }
    outermost
}

fn supports_watcher_registration(params: &InitializeParams) -> bool {
    params
        .capabilities
        .workspace
        .as_ref()
        .and_then(|workspace| workspace.did_change_watched_files.as_ref())
        .and_then(|watched_files| watched_files.dynamic_registration)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn closing_and_watcher_updates_respect_ignore_rules() {
        let root = std::env::temp_dir().join(format!("interop-ignore-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join(".git")).unwrap();
        fs::create_dir(root.join("generated")).unwrap();
        fs::write(root.join(".gitignore"), "generated/\n*.c\n!api.c\n").unwrap();
        let ignored = root.join("generated/api.c");
        let included = root.join("api.c");
        let excluded = root.join("other.c");
        fs::write(&ignored, "void ghost() {}").unwrap();
        let mut server = Server {
            connection: Connection::memory().0,
            index: Index::scan(std::slice::from_ref(&root)),
            roots: vec![root.clone()],
            documents: Documents::default(),
        };
        let uri = uri::from_path(&ignored).unwrap();
        assert!(server.index.file_id(&ignored).is_none());
        server.document_changed(&uri, "void ghost() {}".into());
        assert!(server.index.file_id(&ignored).is_some());
        server.handle_notification(Notification::new(
            DidCloseTextDocument::METHOD.into(),
            json!({"textDocument": {"uri": uri}}),
        ));
        assert!(server.index.file_id(&ignored).is_none());

        fs::write(&included, "void api() {}").unwrap();
        fs::write(&excluded, "void other() {}").unwrap();
        server.handle_notification(Notification::new(DidChangeWatchedFiles::METHOD.into(),
            json!({"changes":[{"uri":uri,"type":2},
              {"uri":uri::from_path(&included),"type":1},{"uri":uri::from_path(&excluded),"type":1}]})));
        assert!(server.index.file_id(&ignored).is_none());
        assert!(server.index.file_id(&excluded).is_none());
        assert!(server.index.file_id(&included).is_some());
        fs::remove_dir_all(root).unwrap();
    }
}
