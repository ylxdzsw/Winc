//! Mu 的展示协议（不是会话日志）。只把已接受的回答合入正文；预览、待批准的命令和
//! 失败重试的片段都可以撤下。历史回放和实时输出用同一个入口。

use std::fmt::Write;

use winc_config::Json;
use winc_i18n::t;

use super::Phase;

pub(super) fn field<'a>(item: &'a Json, key: &str) -> Option<&'a Json> {
    item.as_object()?.get(key)
}

pub(super) fn text<'a>(item: &'a Json, key: &str) -> &'a str {
    field(item, key).and_then(Json::as_str).unwrap_or_default()
}

/// 对象名是 Mu 给的摘要，不能把 Markdown 中任意图片的地址当成本机或远端路径。
pub(crate) fn object_name(url: &str) -> Option<&str> {
    let hash = url.strip_prefix("mu-object:")?;
    (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hash)
}

fn attachments(out: &mut String, item: &Json) {
    for file in field(item, "attachments")
        .and_then(Json::as_array)
        .unwrap_or_default()
    {
        let name = text(file, "filename");
        let url = format!("mu-object:{}", text(file, "object"));
        if text(file, "media_type").starts_with("image/") && object_name(&url).is_some() {
            let _ = writeln!(out, "![{}]({url})\n", plain(name));
        } else {
            let _ = writeln!(
                out,
                "**{}** · {}\n",
                plain(name),
                plain(text(file, "media_type"))
            );
        }
    }
}

fn plain(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

pub(super) fn code(out: &mut String, language: &str, body: &str) {
    if body.is_empty() {
        return;
    }
    let fence = "`".repeat(3.max(1 + body.split(|c| c != '`').map(str::len).max().unwrap_or(0)));
    let _ = writeln!(
        out,
        "{fence}{language}\n{body}{}{fence}\n",
        if body.ends_with('\n') { "" } else { "\n" }
    );
}

fn summary(out: &mut String, title: &str) {
    let title = title
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace(['\n', '\r'], " ");
    let _ = writeln!(out, "<details>\n<summary>{title}</summary>\n");
}

fn note(out: &mut String, msg: &str) {
    if !msg.is_empty() {
        let _ = writeln!(out, "*{}*\n", plain(msg));
    }
}

fn title(args: &Json) -> String {
    let name = text(args, "title");
    let risk = text(args, "risk");
    let mut s = if name.is_empty() { "Bash" } else { name }.to_owned();
    if !risk.is_empty() {
        let _ = write!(s, " · {risk}");
    }
    s
}

fn command(out: &mut String, args: &Json) {
    code(out, "", text(args, "cwd"));
    code(out, "bash", text(args, "command"));
    if !text(args, "stdin").is_empty() {
        out.push_str("**stdin**\n\n");
        code(out, "", text(args, "stdin"));
    }
}

#[derive(Default)]
struct Attempt {
    reasoning: String,
    answer: String,
}

impl Attempt {
    fn write(&self, out: &mut String) {
        if !self.reasoning.is_empty() {
            summary(out, t!("mu-thinking"));
            code(out, "", &self.reasoning);
            out.push_str("</details>\n\n");
        }
        if !self.answer.is_empty() {
            out.push_str(&self.answer);
            out.push_str("\n\n");
        }
    }
}

struct Tool {
    args: Json,
    output: String,
}

impl Tool {
    fn write(&self, out: &mut String, status: &str) {
        summary(out, &format!("{} · {status}", title(&self.args)));
        command(out, &self.args);
        code(out, "", &self.output);
        out.push_str("</details>\n\n");
    }
}

#[derive(Default)]
pub(super) struct Transcript {
    body: String,
    attempt: Attempt,
    tool: Option<Tool>,
    progress: String,
    trap: Option<Json>,
    internal: bool,
    pending: bool,
    outcome: Option<Phase>,
    pub(super) title: String,
}

impl Transcript {
    pub(super) fn render(&self) -> String {
        let mut out = self.body.clone();
        if !self.internal {
            self.attempt.write(&mut out);
        }
        if let Some(tool) = &self.tool {
            tool.write(&mut out, t!("mu-running"));
        }
        if let Some(args) = &self.trap {
            let _ = writeln!(out, "**{}** · {}\n", t!("mu-approval"), plain(&title(args)));
            command(&mut out, args);
        }
        note(&mut out, &self.progress);
        out
    }

    pub(super) fn begin(&mut self) {
        self.trap = None;
        self.outcome = None;
        self.progress = t!("mu-running").to_owned();
    }

    pub(super) fn push(&mut self, event: Json) {
        let Json::Object(map) = event else { return };
        let Some((kind, value)) = map.into_iter().next() else {
            return;
        };
        let part = value.as_str().unwrap_or_default();
        let status = text(&value, "status");
        match kind.as_str() {
            "user" => {
                self.internal = field(&value, "internal").and_then(Json::as_bool) == Some(true);
                if self.internal {
                    return;
                }
                self.pending = true;
                self.outcome = None;
                let prompt = text(&value, "text");
                if self.title.is_empty() {
                    self.title = prompt
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .take(72)
                        .collect();
                }
                if !self.body.is_empty() {
                    self.body.push_str("---\n\n");
                }
                for line in prompt.lines() {
                    let _ = writeln!(self.body, "> {}  ", plain(line));
                }
                self.body.push('\n');
                attachments(&mut self.body, &value);
            }
            "thinking" => self.progress = t!("mu-thinking").to_owned(),
            "reasoning" => self.attempt.reasoning.push_str(part),
            "assistant" => {
                self.progress.clear();
                self.attempt.answer.push_str(part);
            }
            "response" => {
                let attempt = std::mem::take(&mut self.attempt);
                if status == "accepted" && !self.internal {
                    attempt.write(&mut self.body);
                }
            }
            "preparing" => {
                self.progress = if text(&value, "title").is_empty() {
                    t!("mu-preparing").to_owned()
                } else {
                    title(&value)
                }
            }
            "cancelled" => self.progress.clear(),
            "bash" => {
                self.progress.clear();
                self.tool = Some(Tool {
                    args: value,
                    output: String::new(),
                });
            }
            "output" => {
                if let Some(tool) = &mut self.tool {
                    // 限制保留的预览大小；仍持续排空子进程输出。
                    const LIMIT: usize = 64 << 10;
                    let room = LIMIT.saturating_sub(tool.output.len());
                    if room > 0 {
                        let mut end = room.min(part.len());
                        while !part.is_char_boundary(end) {
                            end -= 1;
                        }
                        tool.output.push_str(&part[..end]);
                        if part.len() >= room {
                            tool.output.push_str("\n…");
                        }
                    }
                }
            }
            "exit" | "failure" => {
                if let Some(tool) = self.tool.take() {
                    let mut label =
                        if let Some(code) = field(&value, "code").and_then(Json::as_number) {
                            format!("exit {code}")
                        } else {
                            text(&value, "message").to_owned()
                        };
                    if let Some(ms) = field(&value, "elapsed_ms").and_then(Json::as_number) {
                        let _ = write!(label, " · {ms} ms");
                    }
                    tool.write(&mut self.body, &label);
                }
                attachments(&mut self.body, &value);
            }
            "trap" => {
                self.progress.clear();
                self.trap = Some(value);
            }
            "retry" => {
                self.progress = format!("{} · {}", t!("mu-retrying"), text(&value, "reason"))
            }
            "notice" => note(&mut self.body, part),
            "compaction" if status == "applied" => {
                self.internal = false;
                self.progress.clear();
                note(&mut self.body, t!("mu-compacted"));
            }
            "compaction" => self.progress = t!("mu-compacting").to_owned(),
            "done" => {
                self.progress.clear();
                self.pending = status != "success";
                self.outcome = Some(match status {
                    "success" => Phase::Idle,
                    "trapped" if self.trap.is_some() => Phase::Trapped,
                    "failed" => Phase::Failed,
                    _ => Phase::Interrupted,
                });
                if let Some(pct) = field(&value, "context_percent").and_then(Json::as_number) {
                    note(&mut self.body, &format!("{pct:.1}% {}", t!("mu-context")));
                }
                self.progress = text(&value, "message").to_owned();
            }
            _ => {}
        }
    }

    pub(super) fn finish(&mut self, result: Result<i32, String>, replay: bool) -> Phase {
        self.attempt = Attempt::default();
        self.tool = None;
        match result {
            Ok(3) if !replay && self.outcome == Some(Phase::Trapped) => Phase::Trapped,
            Ok(0) if replay && self.pending => Phase::Interrupted,
            Ok(0) => {
                self.progress.clear();
                self.outcome.unwrap_or(Phase::Idle)
            }
            Err(error) => {
                self.trap = None;
                self.progress = error;
                if self.outcome == Some(Phase::Interrupted) {
                    Phase::Interrupted
                } else {
                    Phase::Failed
                }
            }
            _ => Phase::Failed,
        }
    }
}
