//! 工作区里的 Mu 会话。一个会话可以有多个视图，也可以在确认关闭最后一个视图后继续运行。
//! 工作目录始终是本窗口的主目录。会话历史只由 Mu 读写，Winc 仅记录打开的会话 ID。

mod composer;
mod context;
mod transcript;
mod turn;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, mpsc};

use winc_config::Json;
use winc_editor::mu::{Cancel, Client};
use winc_editor::{Document, DocumentId, Reading, background};
use winc_i18n::t;

use self::transcript::Transcript;
pub(crate) use self::transcript::object_name;
use super::{App, NoticeAction, NoticeKind, TextField, UserEvent};
use crate::winc::WindowProxy;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum Phase {
    #[default]
    Idle,
    Loading,
    Running,
    Trapped,
    Interrupted,
    Failed,
}

pub(crate) struct SessionRow {
    pub id: String,
    pub title: String,
    pub updated_at: String,
    pub running: bool,
    pub attention: bool,
}

impl SessionRow {
    fn new(id: String, title: String) -> Self {
        Self {
            id,
            title,
            updated_at: String::new(),
            running: false,
            attention: false,
        }
    }
}

struct Conversation {
    id: String,
    title: String,
    phase: Phase,
    draft: TextField,
    images: Vec<Vec<u8>>,
    model: String,
    trap: String,
    transcript: Transcript,
    view: Arc<str>,
    job: Option<Cancel>,
}

impl Conversation {
    fn new(id: String, title: String) -> Self {
        Self {
            id,
            title,
            phase: Phase::Idle,
            draft: TextField::multiline(),
            images: Vec::new(),
            model: String::new(),
            trap: String::new(),
            transcript: Transcript::default(),
            view: Arc::from(""),
            job: None,
        }
    }
}

impl Drop for Conversation {
    fn drop(&mut self) {
        if let Some(job) = &self.job {
            job.cancel();
        }
    }
}

enum Update {
    Detected(u64, Option<Client>),
    Listed(u64, Result<Vec<SessionRow>, String>),
    Created(DocumentId, String),
    Unsent(DocumentId, String, Vec<Vec<u8>>),
    Streaming(DocumentId, Arc<str>),
    Finished(DocumentId, Phase, Box<Transcript>),
}

struct Sender(mpsc::Sender<Update>, Option<WindowProxy>);

impl Sender {
    fn send(&self, update: Update) {
        if self.0.send(update).is_ok()
            && let Some(proxy) = &self.1
        {
            let _ = proxy.send_event(UserEvent::Mu);
        }
    }
}

pub(crate) struct State {
    client: Option<Client>,
    probe: u64,
    checked: bool,
    listing: u64,
    rows: Vec<SessionRow>,
    docs: HashMap<DocumentId, Conversation>,
    updates: (mpsc::Sender<Update>, mpsc::Receiver<Update>),
}

impl Default for State {
    fn default() -> Self {
        Self {
            client: None,
            probe: 0,
            checked: false,
            listing: 0,
            rows: Vec::new(),
            docs: HashMap::new(),
            updates: mpsc::channel(),
        }
    }
}

fn list(client: &Client) -> Result<Vec<SessionRow>, String> {
    let data = client.capture(&["sessions", "--json", "--limit", "200"])?;
    let Some(Json::Array(items)) = Json::parse(&data) else {
        return Err(t!("mu-invalid-list").to_owned());
    };
    let mut rows = Vec::new();
    // 按 Mu 给出的活动时间顺序显示，标题为空的会话不拿 ID 当作标题。
    for item in items {
        let id = transcript::text(&item, "id");
        if id.is_empty() {
            continue;
        }
        let title = transcript::text(&item, "title");
        let mut row = SessionRow::new(
            id.to_owned(),
            if title.is_empty() {
                t!("mu-new")
            } else {
                title
            }
            .to_owned(),
        );
        row.updated_at = transcript::text(&item, "updated_at").to_owned();
        rows.push(row);
    }
    Ok(rows)
}

impl App {
    fn mu_sender(&self) -> Sender {
        Sender(self.mu.updates.0.clone(), self.link.proxy.clone())
    }

    pub(crate) fn mu_available(&self) -> bool {
        self.mu.client.is_some()
    }

    pub(crate) fn mu_sessions(&self) -> &[SessionRow] {
        &self.mu.rows
    }

    pub(crate) fn active_mu_id(&self) -> Option<&str> {
        self.editor.active()?.mu.as_deref()
    }

    pub(crate) fn mu_state(&self, doc: DocumentId) -> Phase {
        self.mu.docs.get(&doc).map_or(Phase::Loading, |c| c.phase)
    }

    pub(crate) fn mu_draft(&self, doc: DocumentId) -> Option<&TextField> {
        self.mu.docs.get(&doc).map(|c| &c.draft)
    }

    pub(crate) fn mu_draft_mut(&mut self, doc: DocumentId) -> &mut TextField {
        &mut self.mu.docs.get_mut(&doc).expect("Mu document").draft
    }

    pub(crate) fn mu_running(&self, doc: DocumentId) -> bool {
        self.mu_state(doc) == Phase::Running
    }

    pub(crate) fn any_mu_running(&self) -> bool {
        self.mu.docs.values().any(|c| c.phase == Phase::Running)
    }

    pub(crate) fn end_mu_workspace(&mut self) {
        // 新工作区有自己的收件箱，旧进程迟到的结果不会落到新标签上。
        self.mu = State::default();
    }

    /// 进程即将退出，不能只在 Drop 标记取消：后台线程还来不及通知子进程就会退出。
    /// 各会话一起停，给 SIGINT 和随后的强制结束留出时间，连接卡住也不无限等。
    pub(super) fn shutdown_mu(&mut self) {
        let mut pending = 0;
        for job in self.mu.docs.values().filter_map(|c| c.job.as_ref()) {
            job.cancel();
            pending += 1;
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while pending > 0 {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            match self.mu.updates.1.recv_timeout(remaining) {
                Ok(Update::Finished(..)) => pending -= 1,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        self.end_mu_workspace();
    }

    pub(crate) fn mu_closed(&mut self, doc: DocumentId) {
        if self.focus == super::Focus::MuPrompt && self.active_mu_id().is_none() {
            self.focus = super::Focus::Editor;
        }
        if !matches!(self.mu_state(doc), Phase::Running | Phase::Trapped) {
            self.mu.docs.remove(&doc);
        }
    }

    pub(super) fn detect_mu(&mut self) {
        let Some(root) = self.editor.root().map(Path::to_owned) else {
            return;
        };
        let sender = self.mu_sender();
        self.mu.probe += 1;
        let ticket = self.mu.probe;
        let shell = self.format.formatter.shell().clone();
        background::spawn_blocking(move || {
            sender.send(Update::Detected(ticket, Client::detect(&root, &shell)))
        });
    }

    pub(super) fn mu_paths_changed(&mut self, rescan: bool, paths: &[std::path::PathBuf]) {
        let Some(root) = self.editor.root() else {
            return;
        };
        let marker = winc_backend::join(root, ".mu");
        if rescan || paths.contains(&marker) {
            self.detect_mu();
        } else if self.mu_browser_visible() && !self.any_mu_running() {
            let sessions = winc_backend::join(&marker, "sessions");
            if paths.iter().any(|path| path.starts_with(&sessions)) {
                self.refresh_mu_sessions();
            }
        }
    }

    pub(crate) fn refresh_mu_sessions(&mut self) {
        let Some(client) = self.mu.client.clone() else {
            return;
        };
        let sender = self.mu_sender();
        self.mu.listing += 1;
        let ticket = self.mu.listing;
        background::spawn_blocking(move || sender.send(Update::Listed(ticket, list(&client))));
    }

    fn update_mu_rows(&mut self) {
        for row in &mut self.mu.rows {
            row.running = false;
            row.attention = false;
        }
        for c in self.mu.docs.values().filter(|c| !c.id.is_empty()) {
            let rows = &mut self.mu.rows;
            let row = if let Some(index) = rows.iter().position(|row| row.id == c.id) {
                &mut rows[index]
            } else {
                rows.insert(0, SessionRow::new(c.id.clone(), c.title.clone()));
                &mut rows[0]
            };
            row.running = c.phase == Phase::Running;
            row.attention = matches!(c.phase, Phase::Trapped | Phase::Failed | Phase::Interrupted);
        }
    }

    pub(super) fn poll_mu(&mut self) {
        while let Ok(update) = self.mu.updates.1.try_recv() {
            match update {
                Update::Detected(ticket, client) if ticket == self.mu.probe => {
                    self.mu.checked = true;
                    self.mu.client = client;
                    self.mu.listing += 1;
                    if self.mu_available() {
                        if self.mu_browser_visible() || !self.mu.docs.is_empty() {
                            self.refresh_mu_sessions();
                        }
                    } else {
                        self.mu.rows.clear();
                    }
                    let waiting: Vec<_> = self
                        .editor
                        .documents
                        .iter()
                        .filter(|doc| doc.mu.is_some() && !self.mu.docs.contains_key(&doc.id))
                        .map(|d| d.id)
                        .collect();
                    for doc in waiting {
                        self.restore_mu(doc);
                    }
                    self.relayout();
                }
                Update::Listed(ticket, result) if ticket == self.mu.listing => match result {
                    Ok(rows) => {
                        self.mu.rows = rows;
                        self.update_mu_rows();
                    }
                    Err(error) => self.notify(NoticeKind::Error, error),
                },
                Update::Created(doc, id) => {
                    if let Some(c) = self.mu.docs.get_mut(&doc) {
                        c.id.clone_from(&id);
                        if let Some(d) = self.editor.document_mut(doc) {
                            d.mu = Some(id);
                        }
                        self.update_mu_rows();
                        self.remember_session();
                    }
                }
                Update::Streaming(doc, view) => self.mu_view(doc, view),
                Update::Unsent(doc, text, images) => {
                    // 启动失败时把尚未进入对话的文字放回来，但不覆盖等待期间新写的内容。
                    if let Some(c) = self.mu.docs.get_mut(&doc)
                        && c.draft.text().is_empty()
                    {
                        c.images = images;
                        c.draft.insert(&text);
                    }
                }
                Update::Finished(doc, phase, transcript) => self.finish_mu(doc, phase, *transcript),
                _ => {}
            }
        }
        self.request_redraw();
    }

    fn mu_view(&mut self, doc: DocumentId, view: Arc<str>) {
        if let Some(c) = self.mu.docs.get_mut(&doc) {
            c.view = view.clone();
            self.editor.update_reading(doc, Reading::Ready(view));
        }
    }

    pub(crate) fn restore_mu(&mut self, doc: DocumentId) {
        if !self.mu.checked || self.mu.docs.contains_key(&doc) {
            return;
        }
        if !self.mu_available() {
            self.editor.close_everywhere(doc);
            self.drop_empty_pane();
            self.forget_closed_panes();
            return;
        }
        let Some(id) = self.editor.document(doc).and_then(|d| d.mu.clone()) else {
            return;
        };
        let title = self
            .mu
            .rows
            .iter()
            .find(|r| r.id == id)
            .map_or("Mu", |r| r.title.as_str());
        self.mu
            .docs
            .insert(doc, Conversation::new(id, title.to_owned()));
        self.run_mu(doc, turn::Action::Replay);
    }

    pub(crate) fn new_mu(&mut self) {
        self.open_mu("");
    }

    pub(crate) fn open_mu(&mut self, id: &str) {
        if !self.mu_available() {
            return;
        }
        if let Some(notice) = self.notices.cards().iter().find(|notice| {
            matches!(&notice.action, Some(NoticeAction::OpenMu(root, session)) if session == id && Some(root.as_path()) == self.editor.root())
        }) {
            self.close_notice(notice.id);
        }
        let existing = self.mu.docs.iter().find_map(|(&doc, c)| {
            (c.id == id && (!id.is_empty() || c.phase == Phase::Idle && c.draft.text().is_empty()))
                .then_some(doc)
        });
        let doc = existing.unwrap_or_else(|| self.editor.allocate_id());
        if let Some(index) = self.editor.index_of(doc) {
            if index >= self.editor.tab_count()
                && let Some(pane) = self
                    .editor
                    .panes
                    .tree
                    .panes()
                    .into_iter()
                    .find(|p| self.editor.pane_tabs(*p).0.contains(&doc))
            {
                self.focus_pane(pane);
            }
            if let Some(index) = self.editor.index_of(doc) {
                self.activate_tab(index);
            }
        } else {
            self.auto_save_active();
            self.leave_editor_terminal();
            let title = self
                .mu
                .rows
                .iter()
                .find(|r| r.id == id)
                .map_or(t!("mu-new"), |r| r.title.as_str());
            let c = self
                .mu
                .docs
                .entry(doc)
                .or_insert_with(|| Conversation::new(id.to_owned(), title.to_owned()));
            let mut tab = Document::mu(doc, &c.title, c.id.clone());
            tab.reading = Some(Reading::Ready(c.view.clone()));
            let index = self.editor.insert_document(tab);
            self.activate_tab(index);
            if existing.is_none() && !id.is_empty() {
                self.run_mu(doc, turn::Action::Replay);
            }
        }
        self.focus_mu_prompt();
    }
}
