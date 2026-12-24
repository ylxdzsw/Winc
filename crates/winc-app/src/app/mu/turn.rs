//! 每轮一个子进程。后台归并 JSONL 片段，历史回放只在结束后交付一次；实时回答
//! 限制刷新频率，不让长输出挤满窗口的事件队列。

use std::time::{Duration, Instant};

use super::*;

pub(super) enum Action {
    Replay,
    Prompt(String),
    Compact(String),
    Retry { approve: bool },
}

impl App {
    pub(crate) fn submit_mu(&mut self) {
        let Some(doc) = self.editor.active().map(|d| d.id) else {
            return;
        };
        let Some(c) = self.mu.docs.get_mut(&doc) else {
            return;
        };
        if c.job.is_some() || c.draft.text().trim().is_empty() {
            return;
        }
        let input = c.draft.text().to_owned();
        let (cmd, value) = input
            .trim()
            .split_once(char::is_whitespace)
            .unwrap_or((input.trim(), ""));
        let value = value.trim();
        let action = match cmd {
            "/new" if value.is_empty() => {
                c.draft = TextField::multiline();
                self.new_mu();
                return;
            }
            "/model" | "/trap" => {
                let setting = if cmd == "/model" {
                    &mut c.model
                } else {
                    &mut c.trap
                };
                if cmd == "/trap"
                    && !matches!(
                        value,
                        "" | "default" | "off" | "destructive" | "reversible" | "all"
                    )
                {
                    self.flash("/trap default | off | destructive | reversible | all");
                    return;
                }
                if !value.is_empty() {
                    *setting = if value == "default" {
                        String::new()
                    } else {
                        value.to_owned()
                    };
                }
                c.draft = TextField::multiline();
                let value = if setting.is_empty() {
                    "default"
                } else {
                    setting.as_str()
                };
                let message = format!("{cmd} {value}");
                self.flash(message);
                return;
            }
            "/retry" | "/approve" if value.is_empty() => {
                c.draft = TextField::multiline();
                self.retry_mu(cmd == "/approve");
                return;
            }
            "/compact" if !c.id.is_empty() => Action::Compact(value.to_owned()),
            _ => Action::Prompt(input),
        };
        self.run_mu(doc, action);
    }

    pub(crate) fn stop_mu(&mut self) {
        if let Some(job) = self
            .editor
            .active()
            .and_then(|d| self.mu.docs.get(&d.id))
            .and_then(|c| c.job.as_ref())
        {
            job.cancel();
        }
    }

    pub(crate) fn retry_mu(&mut self, approve: bool) {
        let Some(doc) = self.editor.active().map(|d| d.id) else {
            return;
        };
        let Some(c) = self.mu.docs.get(&doc) else {
            return;
        };
        if c.id.is_empty() || (approve && c.phase != Phase::Trapped) {
            return;
        }
        self.run_mu(doc, Action::Retry { approve });
    }

    pub(super) fn run_mu(&mut self, doc: DocumentId, action: Action) {
        let (Some(client), Some(root)) = (
            self.mu.client.clone(),
            self.editor.root().map(Path::to_owned),
        ) else {
            return self.flash(t!("mu-missing"));
        };
        let sender = self.mu_sender();
        let Some(c) = self.mu.docs.get_mut(&doc).filter(|c| c.job.is_none()) else {
            return;
        };
        let replay = matches!(action, Action::Replay);
        let images = if matches!(action, Action::Prompt(_)) {
            std::mem::take(&mut c.images)
        } else {
            Vec::new()
        };
        let cancel = Cancel::default();
        c.job = Some(cancel.clone());
        c.phase = if replay {
            Phase::Loading
        } else {
            Phase::Running
        };
        let mut transcript = std::mem::take(&mut c.transcript);
        let mut session = c.id.clone();
        let model = c.model.clone();
        let trap = c.trap.clone();
        let (command, input, approve) = match action {
            Action::Replay => (Some("transcript"), String::new(), false),
            Action::Retry { approve } => (Some("retry"), String::new(), approve),
            Action::Compact(focus) => (Some("compact"), focus, false),
            Action::Prompt(prompt) => (None, prompt, false),
        };
        if !replay && command != Some("retry") {
            c.draft = TextField::multiline();
            if c.id.is_empty() {
                c.title = input
                    .trim()
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(64)
                    .collect();
                if let Some(d) = self.editor.document_mut(doc) {
                    d.title = Some(c.title.clone());
                }
            }
        }
        let view = if replay {
            Arc::from(t!("mu-loading"))
        } else {
            transcript.begin();
            Arc::from(transcript.render())
        };
        self.mu_view(doc, view);
        self.update_mu_rows();
        self.request_redraw();
        background::spawn_blocking(move || {
            let mut submitted = false;
            let mut temporary = Vec::new();
            let result = (|| {
                if session.is_empty() {
                    session = client.capture(&["new"])?.trim().to_owned();
                    if session.is_empty() {
                        return Err(t!("mu-invalid-list").to_owned());
                    }
                    sender.send(Update::Created(doc, session.clone()));
                }
                let mut args = Vec::new();
                let mut attachments = Vec::new();
                args.extend(command);
                args.extend(["-s", &session, "-o", "jsonl"]);
                let mut input = input.as_str();
                if !replay {
                    args.push("--automated");
                    if approve {
                        args.push("--approve");
                    }
                    if !model.is_empty() && command != Some("compact") {
                        args.extend(["-m", &model]);
                    }
                    if !trap.is_empty() {
                        args.extend(["--trap", &trap]);
                    }
                    if command.is_none() {
                        // 每个附件单独一行，路径作为一个参数而不是 shell 片段。
                        while let Some(file) = input.strip_prefix("/attach ") {
                            let (file, rest) = file.split_once('\n').unwrap_or((file, ""));
                            let file = file.trim();
                            let path = if let Some(index) = file.strip_prefix("clipboard:") {
                                let png = index
                                    .parse::<usize>()
                                    .ok()
                                    .and_then(|i| i.checked_sub(1))
                                    .and_then(|i| images.get(i))
                                    .ok_or_else(|| t!("terminal-upload-no-image").to_owned())?;
                                // Mu 的私有对象目录与子进程在同一主机。PNG 以独占方式创建，
                                // 只存在到 Mu 读入它为止，持久副本仍由 Mu 按摘要管理。
                                let dir = winc_backend::join(&root, ".mu/objects");
                                let path =
                                    winc_editor::paste::save_image(&dir, "winc-clipboard.png", png)
                                        .map_err(|e| e.to_string())?;
                                let name = path.file_name().unwrap().to_string_lossy();
                                let arg = format!(".mu/objects/{name}");
                                temporary.push(path);
                                arg
                            } else {
                                file.to_owned()
                            };
                            attachments.push(path);
                            input = rest;
                        }
                        for file in &attachments {
                            args.extend(["-a", file]);
                        }
                    }
                }
                let mut last = None;
                client.stream(&args, input.as_bytes(), &cancel, |event| {
                    if let Some(user) = transcript::field(&event, "user")
                        && transcript::field(user, "internal").and_then(Json::as_bool) != Some(true)
                    {
                        submitted = true;
                        for path in temporary.drain(..) {
                            let _ = winc_backend::fs::remove_file(path);
                        }
                    }
                    transcript.push(event);
                    let now = Instant::now();
                    if !replay
                        && last.is_none_or(|t| now.duration_since(t) >= Duration::from_millis(50))
                    {
                        sender.send(Update::Streaming(doc, transcript.render().into()));
                        last = Some(now);
                    }
                })
            })();
            for path in temporary {
                let _ = winc_backend::fs::remove_file(path);
            }
            if command.is_none() && result.is_err() && !submitted {
                sender.send(Update::Unsent(doc, input, images));
            }
            let stopped = cancel.is_cancelled() && result.is_err();
            let phase = transcript.finish(result, replay);
            let phase = if stopped { Phase::Interrupted } else { phase };
            sender.send(Update::Finished(doc, phase, Box::new(transcript)));
        });
    }

    pub(super) fn finish_mu(&mut self, doc: DocumentId, phase: Phase, transcript: Transcript) {
        let Some(c) = self.mu.docs.get_mut(&doc) else {
            return;
        };
        let live = c.phase == Phase::Running;
        c.job = None;
        c.phase = phase;
        c.transcript = transcript;
        if !c.transcript.title.is_empty() {
            c.title.clone_from(&c.transcript.title);
        }
        let view = c.transcript.render().into();
        let closed = self.editor.document(doc).is_none();
        if let Some(d) = self.editor.document_mut(doc) {
            d.title = Some(c.title.clone());
        }
        if live
            && self.editor.active().is_none_or(|d| d.id != doc)
            && let Some(root) = self.editor.root()
        {
            let (kind, message) = match phase {
                Phase::Trapped => (NoticeKind::Warning, t!("mu-approval")),
                Phase::Idle => (NoticeKind::Done, t!("mu-finished")),
                _ => (NoticeKind::Warning, t!("mu-stopped")),
            };
            let action = NoticeAction::OpenMu(root.to_owned(), c.id.clone());
            let message = format!("{message} · {}", c.title);
            self.notify_with(kind, message, action);
        }
        self.mu_view(doc, view);
        self.update_mu_rows();
        if closed {
            self.mu_closed(doc);
        }
        if live {
            self.refresh_mu_sessions();
        }
        self.relayout();
    }
}
