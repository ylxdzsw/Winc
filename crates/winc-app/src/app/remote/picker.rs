//! 连接远端主机的选择面板：先选主机，连接后浏览其上的目录并打开。
//!
//! - **主机**：列出 Connector 网关中在线的计算机；输入筛选名称，选中后连接并浏览目录。
//! - **目录**：列出当前目录的子目录和项目文件，第一行是「打开此目录」。输入用来筛选；输入 `/`
//!   进入匹配的目录，也可以写绝对路径、`~/…` 或 `../`。`⇥` 进入选中的目录，输入为空时 `⌫` 回到
//!   上级，`↩` 执行选中的一行，按住 `⌘`（其他系统是 `Ctrl`）的 `↩` 直接打开选中的目录。
//!
//! 目录内容在后台读取并按目录缓存，选中的子目录提前读取，进入时通常不必等待。

mod connector;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use winc_backend::Target;
use winc_i18n::t;
use winit::keyboard::{Key, NamedKey};

use super::After;
use crate::app::animation::Card;
use crate::app::workspace::project::opens_on_host;
use crate::app::{App, Focus, UserEvent};
pub(crate) use connector::Discovery;
use connector::TokenChange;

/// 面板的内容。
pub(crate) struct RemoteList {
    pub(crate) stage: Stage,
    /// 当前显示的各行，由 [`App::remote_picker_refresh`] 按输入重新生成。
    pub(crate) rows: Vec<Row>,
    /// 读过的目录，按主机和路径。
    listings: HashMap<(Target, String), Listing>,
    /// 用于向项目添加目录（见 [`App::browse_remote_to_add`]）：选中的目录加入项目，不打开。
    adding: bool,
}

/// 面板所处的阶段。
pub(crate) enum Stage {
    /// Discover machines through the fixed Connector gateway.
    Connector(Discovery),
    /// 浏览主机 `target` 上的目录 `dir`（绝对路径，根目录以外不以 `/` 结尾）；`home` 是主目录。
    Browse {
        target: Target,
        home: String,
        dir: String,
    },
}

/// 一个目录的读取状态。
enum Listing {
    Loading,
    Ready(Entries),
    Failed(String),
}

/// 一个目录中可以选择的项。
struct Entries {
    /// 子目录名，已排序。
    folders: Vec<String>,
    /// 可以在远端打开的项目文件名（见 [`opens_on_host`]），已排序。
    projects: Vec<String>,
}

/// 面板中的一行。
pub(crate) struct Row {
    /// 主要的文字。
    pub(crate) title: String,
    /// 其后淡色的说明。
    pub(crate) detail: String,
    pub(crate) icon: RowIcon,
    action: RowAction,
}

impl Row {
    /// 这一行选中时在右端提示的按键；没有特别的按键时为 `None`。
    pub(crate) fn hint(&self) -> Option<&'static str> {
        match self.action {
            RowAction::OpenHere | RowAction::Project(_) => {
                Some(t!("workspace-picker-remote-hint-open"))
            }
            RowAction::AddHere => Some(t!("workspace-picker-remote-hint-add")),
            RowAction::Enter(_) => Some(t!("workspace-picker-remote-hint-enter")),
            _ => None,
        }
    }
}

/// 把目录 `dir` 写成便于阅读的样子：主目录 `home` 以内的部分以 `~` 开头；`home` 为空时原样
/// 返回。
fn shorten(dir: &str, home: &str) -> String {
    if home.is_empty() {
        return dir.to_owned();
    }
    match dir.strip_prefix(home) {
        Some("") => "~".to_owned(),
        Some(rest) if rest.starts_with('/') && home != "/" => format!("~{rest}"),
        _ => dir.to_owned(),
    }
}

/// 行首的图标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowIcon {
    Host,
    Folder,
    /// 项目文件，按文件名绘制图标。
    Project,
    /// 打开着的目录：「打开此目录」一行。
    Open,
    /// 管理 Connector 令牌。
    Config,
}

/// 选中一行后执行的操作。
#[derive(Debug, Clone, PartialEq, Eq)]
enum RowAction {
    Refresh,
    Token {
        remove: bool,
    },
    Unavailable(&'static str),
    /// 连接选中的计算机，使用已在网关列表中取得的系统类型。
    Host(Target, String),
    /// 打开正在浏览的目录。
    OpenHere,
    /// 将正在浏览的目录加入项目。
    AddHere,
    /// 进入名为该值的子目录。
    Enter(String),
    /// 打开名为该值的项目文件。
    Project(String),
    /// 回到上级目录。
    Up,
}

/// 后台读好的目录：主机、路径，以及其中可以选择的项或失败的原因。
type Listed = (Target, String, Result<Entries, String>);

/// 后台读取目录的结果，由 [`App::poll_remote_listings`] 取走。
#[derive(Default)]
pub(crate) struct Listings(Arc<Mutex<Vec<Listed>>>);

/// 返回目录 `dir` 中名为 `name` 的子目录的路径。
fn child(dir: &str, name: &str) -> String {
    match dir {
        "/" => format!("/{name}"),
        _ => format!("{dir}/{name}"),
    }
}

/// 返回目录 `dir` 的上级目录；根目录的上级是它自己。
fn parent(dir: &str) -> String {
    match dir.rsplit_once('/') {
        Some(("", _)) | None => "/".to_owned(),
        Some((up, _)) => up.to_owned(),
    }
}

/// 从目录 `dir` 出发按 `path` 走到的目录：`/` 开头是绝对路径，`~` 开头相对于主目录 `home`，
/// 其余相对于 `dir`；`.` 忽略，`..` 回到上级。
fn walk(dir: &str, home: &str, path: &str) -> String {
    let (mut at, rest) = if path.starts_with('/') {
        ("/".to_owned(), path)
    } else if let Some(rest) = path.strip_prefix('~') {
        (home.to_owned(), rest)
    } else {
        (dir.to_owned(), path)
    };
    for segment in rest.split('/') {
        match segment {
            "" | "." => {}
            ".." => at = parent(&at),
            name => at = child(&at, name),
        }
    }
    at
}

/// 按输入 `typed` 筛选子目录 `names`：不区分大小写，以它开头的排在包含它的前面，各自保持原来
/// 的顺序。以 `.` 开头的目录只在输入也以 `.` 开头时列出。
fn matching<'a>(names: &'a [String], typed: &str) -> Vec<&'a str> {
    let needle = typed.to_lowercase();
    let hidden = typed.starts_with('.');
    let visible = names.iter().filter(|name| hidden || !name.starts_with('.'));
    let (mut leading, mut containing) = (Vec::new(), Vec::new());
    for name in visible {
        let lower = name.to_lowercase();
        if lower.starts_with(&needle) {
            leading.push(name.as_str());
        } else if lower.contains(&needle) {
            containing.push(name.as_str());
        }
    }
    leading.extend(containing);
    leading
}

/// 读取主机 `target` 上目录 `dir` 中的子目录和项目文件，各自按文件树的顺序排列（在后台线程上
/// 调用）。
///
/// 指向目录或项目文件的符号链接也列出；名字不是有效 UTF-8 的项无法在输入框中表示，不列出。
fn entries(target: &Target, dir: &str) -> Result<Entries, String> {
    let path = winc_backend::virtual_path(target, dir.as_bytes());
    let listed = winc_backend::fs::read_dir(&path).map_err(|e| e.to_string())?;
    let mut found = Entries {
        folders: Vec::new(),
        projects: Vec::new(),
    };
    for entry in listed.flatten() {
        let link = entry.kind.is_symlink();
        let names = if entry.kind.is_dir() || link && winc_backend::fs::is_dir(entry.path()) {
            &mut found.folders
        } else if opens_on_host(Path::new(&entry.name))
            && (entry.kind.is_file() || link && winc_backend::fs::is_file(entry.path()))
        {
            &mut found.projects
        } else {
            continue;
        };
        if let Ok(name) = entry.name.into_string() {
            names.push(name);
        }
    }
    for names in [&mut found.folders, &mut found.projects] {
        names.sort_by(|a, b| winc_editor::natural_cmp(a, b));
    }
    Ok(found)
}

impl App {
    /// 打开 Connector 主机列表（连接命令、项目名菜单、开始页）。
    pub(in crate::app) fn open_remote_picker(&mut self) {
        self.discover_connector(TokenChange::None);
    }

    /// 打开面板的目录阶段：浏览 `target` 上的目录，从主目录 `home` 开始。
    pub(in crate::app) fn open_remote_browser(&mut self, target: Target, home: String) {
        let dir = home.clone();
        self.browse_remote_folder(target, home, dir);
    }

    /// 打开面板的目录阶段：浏览 `target` 上的目录，从 `dir` 开始；`home` 是主目录。
    pub(in crate::app) fn browse_remote_folder(
        &mut self,
        target: Target,
        home: String,
        dir: String,
    ) {
        self.show_remote_picker(Stage::Browse { target, home, dir });
    }

    /// 从主机 `target` 上的目录 `dir` 开始浏览，选中的目录加入项目。
    pub(in crate::app) fn browse_remote_to_add(&mut self, target: Target, dir: String) {
        let home = String::new();
        self.show_remote_picker(Stage::Browse { target, home, dir });
        if let Some(list) = &mut self.overlays.picker.remote {
            list.adding = true;
        }
        self.picker_refresh();
    }

    fn show_remote_picker(&mut self, stage: Stage) {
        self.finish_name_input();
        self.overlays.picker.places = None;
        self.overlays.picker.branch_rows = None;
        self.overlays.picker.location_rows = None;
        self.overlays.picker.folders = false;
        self.overlays.picker.languages = false;
        self.overlays.picker.notices = false;
        self.overlays.picker.vim_list = None;
        // 面板开着换阶段（从目录回到主机）：按换页过渡。
        if self.overlays.picker.open && self.overlays.picker.remote.is_some() {
            self.turn_card(Card::Picker);
        }
        // 已读过的目录留着：从目录阶段回到主机阶段再进来时不必重读。
        let listings =
            (self.overlays.picker.remote.take()).map_or_else(HashMap::new, |list| list.listings);
        self.overlays.picker.remote = Some(RemoteList {
            stage,
            rows: Vec::new(),
            listings,
            adding: false,
        });
        self.overlays.picker.open = true;
        self.overlays.picker.doc = self.editor.active().map(|doc| doc.id);
        self.overlays.picker.input.set_text("");
        self.focus = Focus::Picker;
        self.picker_refresh();
        self.relayout();
        self.reset_blink();
        self.request_redraw();
    }

    /// 按当前的输入重新生成各行。
    pub(in crate::app) fn remote_picker_refresh(&mut self) {
        let typed = self.overlays.picker.input.text().to_owned();
        let Some(list) = self.overlays.picker.remote.as_mut() else {
            return;
        };
        // 目录阶段的输入中出现 `/`：最后一个 `/` 之前的部分是要进入的目录，之后的留作筛选。
        if let Stage::Browse { home, dir, .. } = &mut list.stage
            && let Some((path, rest)) = typed.rsplit_once('/')
        {
            // 单独的 `/` 是根目录：`rsplit_once` 给出的前一部分是空的。
            let path = if path.is_empty() { "/" } else { path };
            *dir = walk(dir, home, path);
            let rest = rest.to_owned();
            self.overlays.picker.input.set_text("");
            self.overlays.picker.input.insert(&rest);
            return self.remote_picker_refresh();
        }
        let adding = list.adding;
        let rows = match &list.stage {
            Stage::Connector(discovery) => discovery.rows(&typed),
            Stage::Browse { target, home, dir } => {
                let (target, home, dir) = (target.clone(), home.clone(), dir.clone());
                self.fetch_remote_listing(&target, &dir);
                self.folder_rows(&target, (&home, &dir), &typed, adding)
            }
        };
        self.overlays.picker.hits = (0..rows.len()).collect();
        if let Some(list) = self.overlays.picker.remote.as_mut() {
            list.rows = rows;
        }
        self.prefetch_remote_listing();
    }

    /// 目录阶段的各行：没有输入时是「打开此目录」、上级目录、各个子目录和项目文件，有输入时是
    /// 匹配的子目录和项目文件。目录尚未读好或读取失败时只有前两行，原因见
    /// [`App::remote_picker_message`]。
    ///
    /// `adding` 为真时第一行为「添加此目录」，不列出项目文件。
    fn folder_rows(
        &self,
        target: &Target,
        (home, dir): (&str, &str),
        typed: &str,
        adding: bool,
    ) -> Vec<Row> {
        let mut rows = Vec::new();
        if typed.is_empty() {
            let (title, action) = if adding {
                (t!("workspace-picker-remote-add-here"), RowAction::AddHere)
            } else {
                (t!("workspace-picker-remote-open-here"), RowAction::OpenHere)
            };
            rows.push(Row {
                title: title.to_owned(),
                detail: shorten(dir, home),
                icon: RowIcon::Open,
                action,
            });
            if dir != "/" {
                rows.push(Row {
                    title: "..".to_owned(),
                    detail: shorten(&parent(dir), home),
                    icon: RowIcon::Folder,
                    action: RowAction::Up,
                });
            }
        }
        let listing = (self.overlays.picker.remote.as_ref())
            .and_then(|list| list.listings.get(&(target.clone(), dir.to_owned())));
        let Some(Listing::Ready(entries)) = listing else {
            return rows;
        };
        let row = |name: &str, icon, action| Row {
            title: name.to_owned(),
            detail: String::new(),
            icon,
            action,
        };
        let folders = matching(&entries.folders, typed).into_iter();
        rows.extend(folders.map(|name| row(name, RowIcon::Folder, RowAction::Enter(name.into()))));
        // 向项目添加的是目录，不列出项目文件。
        if !adding {
            let projects = matching(&entries.projects, typed).into_iter();
            let open = |name: &str| row(name, RowIcon::Project, RowAction::Project(name.into()));
            rows.extend(projects.map(open));
        }
        rows
    }

    /// 列表下方（或代替列表）显示的说明：正在读取、读取失败，或没有匹配的项。
    pub(crate) fn remote_picker_message(&self) -> Option<String> {
        let list = self.overlays.picker.remote.as_ref()?;
        let typed = self.overlays.picker.input.text();
        match &list.stage {
            Stage::Connector(discovery) => discovery.message(&list.rows),
            Stage::Browse { target, dir, .. } => {
                match list.listings.get(&(target.clone(), dir.clone())) {
                    None | Some(Listing::Loading) => {
                        Some(t!("workspace-picker-remote-loading").to_owned())
                    }
                    Some(Listing::Failed(error)) => {
                        Some(t!("workspace-picker-remote-failed", error = error.as_str()))
                    }
                    Some(Listing::Ready(entries)) => {
                        let none = matching(&entries.folders, typed).is_empty()
                            && (list.adding || matching(&entries.projects, typed).is_empty());
                        (none && !typed.is_empty())
                            .then(|| t!("workspace-picker-remote-no-folders").to_owned())
                    }
                }
            }
        }
    }

    /// 正在浏览的主机；主机阶段和面板未打开时为 `None`。显示在输入框的右端。
    pub(crate) fn remote_picker_host(&self) -> Option<&str> {
        match &self.overlays.picker.remote.as_ref()?.stage {
            Stage::Browse { target, .. } => Some(target.connector_name()),
            Stage::Connector(_) => None,
        }
    }

    /// 执行选中的一行。按住 `⌘`（其他系统是 `Ctrl`）时直接打开选中的目录，不进入。
    pub(in crate::app) fn remote_picker_accept(&mut self) {
        let Some(list) = self.overlays.picker.remote.as_ref() else {
            return;
        };
        let row = (self.overlays.picker.hits.get(self.overlays.picker.selected))
            .and_then(|&i| list.rows.get(i));
        let Some(action) = row.map(|row| row.action.clone()) else {
            return;
        };
        let directly = if cfg!(target_os = "macos") {
            self.pointer.modifiers.super_key()
        } else {
            self.pointer.modifiers.control_key()
        };
        let browsing = match &list.stage {
            Stage::Browse { target, dir, .. } => Some((target.clone(), dir.clone())),
            Stage::Connector(_) => None,
        };
        let adding = list.adding;
        match (action, browsing) {
            (RowAction::Refresh, _) => self.open_remote_picker(),
            (RowAction::Token { remove }, _) => self.open_connector_token(remove),
            (RowAction::Unavailable(message), _) => {
                self.notify(crate::app::NoticeKind::Error, message)
            }
            (RowAction::Host(target, system), _) => {
                self.close_picker();
                self.remote_open_on(target, String::new(), After::Browse, Some(system));
            }
            (RowAction::OpenHere, Some((target, dir))) => {
                self.close_picker();
                self.remote_open(target, dir, After::Open);
            }
            (RowAction::AddHere, Some((target, dir))) => {
                self.close_picker();
                self.add_folder(&winc_backend::virtual_path(&target, dir.as_bytes()));
            }
            (RowAction::Enter(name), Some((target, dir))) if directly && adding => {
                self.close_picker();
                let path = child(&dir, &name);
                self.add_folder(&winc_backend::virtual_path(&target, path.as_bytes()));
            }
            (RowAction::Enter(name), Some((target, dir))) if directly => {
                self.close_picker();
                self.remote_open(target, child(&dir, &name), After::Open);
            }
            (RowAction::Enter(name), Some((_, dir))) => self.remote_picker_go(child(&dir, &name)),
            (RowAction::Project(name), Some((target, dir))) => {
                self.close_picker();
                self.remote_open(target, child(&dir, &name), After::Open);
            }
            (RowAction::Up, Some((_, dir))) => self.remote_picker_go(parent(&dir)),
            (
                RowAction::OpenHere
                | RowAction::AddHere
                | RowAction::Enter(_)
                | RowAction::Project(_)
                | RowAction::Up,
                None,
            ) => {}
        }
    }

    /// 目录阶段改为浏览 `dir`，清空输入。
    fn remote_picker_go(&mut self, to: String) {
        if let Some(Stage::Browse { dir, .. }) =
            self.overlays.picker.remote.as_mut().map(|l| &mut l.stage)
        {
            *dir = to;
        }
        self.overlays.picker.input.set_text("");
        self.picker_refresh();
        self.relayout();
        self.request_redraw();
    }

    /// 目录阶段按 `Esc`：回到主机面板（上一步），返回真；主机阶段返回假，由调用方关闭面板。
    pub(in crate::app) fn remote_picker_back(&mut self) -> bool {
        let browsing = (self.overlays.picker.remote.as_ref())
            .is_some_and(|list| matches!(list.stage, Stage::Browse { .. }));
        if browsing {
            self.open_remote_picker();
        }
        browsing
    }

    /// 目录阶段 `⇥` 进入选中的目录，输入为空时 `⌫` 回到上级。
    pub(in crate::app) fn remote_picker_key(&mut self, key: &Key) -> bool {
        let Some(list) = self.overlays.picker.remote.as_ref() else {
            return false;
        };
        let row = (self.overlays.picker.hits.get(self.overlays.picker.selected))
            .and_then(|&i| list.rows.get(i));
        let Stage::Browse { dir, .. } = &list.stage else {
            return false;
        };
        match key {
            Key::Named(NamedKey::Tab) => {
                match row.map(|row| &row.action) {
                    Some(RowAction::Enter(name)) => self.remote_picker_go(child(dir, name)),
                    Some(RowAction::Up) => self.remote_picker_go(parent(dir)),
                    _ => {}
                }
                true
            }
            Key::Named(NamedKey::Backspace) if self.overlays.picker.input.text().is_empty() => {
                if dir != "/" {
                    self.remote_picker_go(parent(dir));
                }
                true
            }
            _ => false,
        }
    }

    /// 在后台读取 `target` 上的目录 `dir`；已读过或正在读取时不重复。
    fn fetch_remote_listing(&mut self, target: &Target, dir: &str) {
        let Some(list) = self.overlays.picker.remote.as_mut() else {
            return;
        };
        let key = (target.clone(), dir.to_owned());
        if list.listings.contains_key(&key) {
            return;
        }
        list.listings.insert(key, Listing::Loading);
        let results = Arc::clone(&self.remote.listed.0);
        let (target, dir) = (target.clone(), dir.to_owned());
        self.spawn_blocking_then(UserEvent::RemoteListed, move || {
            let listed = entries(&target, &dir);
            let mut results = results.lock().unwrap_or_else(PoisonError::into_inner);
            results.push((target, dir, listed));
        });
    }

    /// 提前读取选中的那个子目录：进入时通常已经读好。
    pub(in crate::app) fn prefetch_remote_listing(&mut self) {
        let Some(list) = self.overlays.picker.remote.as_ref() else {
            return;
        };
        let Stage::Browse { target, dir, .. } = &list.stage else {
            return;
        };
        let row = (self.overlays.picker.hits.get(self.overlays.picker.selected))
            .and_then(|&i| list.rows.get(i));
        let next = match row.map(|row| &row.action) {
            Some(RowAction::Enter(name)) => child(dir, name),
            Some(RowAction::Up) => parent(dir),
            _ => return,
        };
        let target = target.clone();
        self.fetch_remote_listing(&target, &next);
    }

    /// 收下后台读好的目录；正在浏览的目录读好时重新生成各行，选中的行保持不变。
    pub(in crate::app) fn poll_remote_listings(&mut self) {
        self.poll_connector_picker();
        let listed: Vec<Listed> = {
            let mut results = (self.remote.listed.0.lock()).unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *results)
        };
        let Some(list) = self.overlays.picker.remote.as_mut() else {
            return;
        };
        let mut shown = false;
        for (target, dir, entries) in listed {
            if let Stage::Browse {
                target: at,
                dir: here,
                ..
            } = &list.stage
            {
                shown |= *at == target && *here == dir;
            }
            let listing = match entries {
                Ok(entries) => Listing::Ready(entries),
                Err(error) => Listing::Failed(error),
            };
            list.listings.insert((target, dir), listing);
        }
        if shown {
            self.picker_refresh();
            self.relayout();
            self.request_redraw();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_paths_walk_from_the_folder_being_browsed() {
        let at = |path| walk("/home/me/src", "/home/me", path);
        assert_eq!(at("app"), "/home/me/src/app");
        assert_eq!(at("app/ui"), "/home/me/src/app/ui");
        assert_eq!(at(".."), "/home/me");
        assert_eq!(at("../../.."), "/");
        assert_eq!(at("../../../.."), "/");
        assert_eq!(at("./a//b/"), "/home/me/src/a/b");
        assert_eq!(at("/"), "/");
        assert_eq!(at("/etc/opt"), "/etc/opt");
        assert_eq!(at("~"), "/home/me");
        assert_eq!(at("~/notes"), "/home/me/notes");
        assert_eq!(
            (child("/", "etc"), parent("/etc"), parent("/")),
            ("/etc".into(), "/".into(), "/".into())
        );
    }

    #[test]
    fn folders_under_the_home_folder_are_shown_with_a_tilde() {
        assert_eq!(shorten("/home/me", "/home/me"), "~");
        assert_eq!(shorten("/home/me/src/app", "/home/me"), "~/src/app");
        // 只是名字的前缀相同，不在主目录之下。
        assert_eq!(shorten("/home/mercury", "/home/me"), "/home/mercury");
        assert_eq!(shorten("/etc", "/home/me"), "/etc");
        assert_eq!(shorten("/etc", "/"), "/etc");
    }

    #[test]
    fn folders_are_filtered_by_what_is_typed() {
        let names: Vec<String> = ["build", "Docs", ".git", "old-docs", "src"]
            .map(String::from)
            .into();
        assert_eq!(matching(&names, ""), ["build", "Docs", "old-docs", "src"]);
        // 以输入开头的在前，包含它的在后；不区分大小写。
        assert_eq!(matching(&names, "do"), ["Docs", "old-docs"]);
        assert_eq!(matching(&names, "D"), ["Docs", "build", "old-docs"]);
        // 以 `.` 开头的目录在输入 `.` 之后才列出。
        assert_eq!(matching(&names, "."), [".git"]);
        assert!(matching(&names, "zzz").is_empty());
    }
}
