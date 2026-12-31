//! 远程模块的测试：模块开关、经连接打开目录和文件、失败的提示，以及最近列表中的远端目录。
//!
//! 服务端在本进程内运行，不访问网关；各项检查放在同一个测试中，因为关闭模块会断开进程内
//! 的全部连接。

use std::os::unix::ffi::OsStrExt;

use winc_backend::remote;

use super::*;
use crate::app::git::form::FormKind;
use crate::app::remote::picker::{Discovery, Stage};
use crate::keymap::Action;

mod diff;
mod features;
mod project;

/// 在本进程内启动服务端并登记为到 `name` 的连接：该目标的虚拟路径指向本机的同名路径。
fn loopback(name: &str) -> winc_backend::Target {
    // 对端在本进程内，没有服务进程的程序可以运行：搜索、列出文件改在对端的线程上进行。
    for (name, run) in winc_search::host::COMMANDS {
        remote::register_builtin(name, run);
    }
    let (requests, to_server) = std::io::pipe().unwrap();
    let (replies, from_server) = std::io::pipe().unwrap();
    std::thread::spawn(move || {
        let _ = remote::serve(requests, from_server);
    });
    let target = winc_backend::Target::connector(name).unwrap();
    let connection = remote::Connection::over(replies, to_server).unwrap();
    remote::register(target.clone(), connection);
    target
}

/// 在面板的输入框中键入 `text`。
fn typed(app: &mut App, text: &str) {
    app.edit_field(|field| field.insert(text));
}

/// 已知目录下新建不必重新读文件、目录或配置；不同文件名仍按各自的规则匹配。
fn warm_remote_create() {
    let dir = sample_folder("remote-warm");
    std::fs::write(
        dir.join(".editorconfig"),
        "root = true\n[*.rs]\nend_of_line = crlf\n",
    )
    .unwrap();
    let target = loopback("remote-warm");
    let root = winc_backend::virtual_path(&target, dir.as_os_str().as_bytes());
    let mut app = blank_app(false);
    app.editor.open_folder(&root).unwrap();
    app.request_redraw();
    app.open_path(&root.join("a.txt"));
    app.start_new_entry(false);
    typed(&mut app, "warm.rs");
    let before = remote::requests(&target);
    app.submit_name_input();
    assert_eq!(remote::requests(&target) - before, 1);
    let ws = app.editor.workspace.as_ref().unwrap();
    assert_eq!(ws.current_path(), Some(root.join("warm.rs").as_path()));
    let doc = app.editor.active_mut().unwrap();
    assert_eq!(doc.line_ending, winc_core::LineEnding::CrLf);
    doc.execute(Command::Insert("hello".into()), 10, 4);
    app.save_active();
    assert_eq!(remote::requests(&target) - before, 2);
    assert_eq!(std::fs::read(dir.join("warm.rs")).unwrap(), b"hello");
    remote::disconnect(&target);
}

/// 服务进程已写入，但回送保存应答时断线。重新连接只核对那一版，绝不重放或吃掉后续输入。
fn interrupted_remote_edit() {
    use std::io::{self, Write};
    use std::sync::atomic::{AtomicBool, Ordering};

    struct CutReply(io::PipeWriter, Arc<AtomicBool>);
    impl Write for CutReply {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if self.1.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            self.0.write(data)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.0.flush()
        }
    }

    let dir = sample_folder("remote-interrupted");
    let local = dir.join("a.txt");
    std::fs::write(&local, "base").unwrap();
    let target = winc_backend::Target::connector("interrupted").unwrap();
    let file = winc_backend::virtual_path(&target, local.as_os_str().as_bytes());
    let (requests, to_server) = io::pipe().unwrap();
    let (replies, from_server) = io::pipe().unwrap();
    let cut = Arc::new(AtomicBool::new(false));
    let output = CutReply(from_server, cut.clone());
    std::thread::spawn(move || {
        let _ = remote::serve(requests, output);
    });
    remote::register(
        target.clone(),
        remote::Connection::over(replies, to_server).unwrap(),
    );
    let mut app = blank_app(false);
    app.open_path(&file);
    let insert = |app: &mut App, s: &str| {
        app.editor
            .active_mut()
            .unwrap()
            .execute(Command::Insert(s.into()), 10, 4);
    };
    insert(&mut app, "first ");
    cut.store(true, Ordering::Relaxed);
    app.save_active();
    assert_eq!(std::fs::read(&local).unwrap(), b"first base");
    let doc = app.editor.active().unwrap();
    assert!(doc.is_dirty() && doc.unconfirmed_bytes().is_some());
    insert(&mut app, "second ");
    let target = loopback("interrupted");
    app.sync_documents(|_| true);
    let doc = app.editor.active_mut().unwrap();
    assert!(doc.is_dirty() && !doc.in_conflict() && doc.unconfirmed_bytes().is_none());
    assert_eq!(doc.text_range(0, usize::MAX).unwrap(), "first second base");
    doc.execute(Command::Undo, 10, 4);
    assert!(!doc.is_dirty());
    assert_eq!(std::fs::read(&local).unwrap(), b"first base");

    // 离线重开已关闭的文本无需连接；两边都改过时保留输入并提示冲突。
    app.close_tab(0);
    remote::disconnect(&target);
    app.open_path(&file);
    assert_eq!(
        app.editor
            .active()
            .unwrap()
            .text_range(0, usize::MAX)
            .unwrap(),
        "first base"
    );
    insert(&mut app, "mine ");
    std::fs::write(&local, "theirs").unwrap();
    let target = loopback("interrupted");
    app.sync_documents(|_| true);
    let doc = app.editor.active().unwrap();
    assert!(doc.is_dirty() && doc.in_conflict());
    assert!(doc.text_range(0, usize::MAX).unwrap().contains("mine "));
    app.resolve_conflict(ConflictAction::Compare);
    assert!(app.editor.active().unwrap().diff.is_some());
    assert_eq!(std::fs::read(&local).unwrap(), b"theirs");
    remote::disconnect(&target);
}

/// 连接远端主机的面板中各行的文字。
fn titles(app: &App) -> Vec<String> {
    let list = app.overlays.picker.remote.as_ref().unwrap();
    (app.overlays.picker.hits.iter())
        .map(|&row| list.rows[row].title.clone())
        .collect()
}

/// 向已打开的主机面板提供固定的网关列表，无需联网。
fn list_machine(app: &mut App, target: &winc_backend::Target) {
    let machine = winc_connector::Machine {
        name: target.connector_name().into(),
        system: "linux".into(),
        spawn: true,
    };
    app.overlays.picker.remote.as_mut().unwrap().stage =
        Stage::Connector(Discovery::Ready(vec![machine]));
    app.picker_refresh();
}

#[test]
fn a_folder_on_a_connected_host_opens_as_the_workspace() {
    let dir = sample_folder("remote-open").canonicalize().unwrap();
    std::os::unix::fs::symlink(&dir, dir.with_extension("link")).unwrap();
    let repository = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&dir)
        .status()
        .is_ok_and(|status| status.success());
    let mut app = blank_app(false);
    app.config.git_enabled = Some(true);
    // 测试线程相当于界面线程：不允许等待远端的应答，后台任务就地执行时除外。
    remote::forbid_blocking();
    warm_remote_create();
    interrupted_remote_edit();
    folders_on_a_remote_host_are_not_taken_for_files();
    diff::a_remote_diff_keeps_its_working_tree_side();
    crumb_menus_on_a_remote_host_list_the_folder();
    features::features_work_in_a_remote_workspace();
    #[cfg(target_os = "macos")]
    pdfs_on_a_remote_host_open_in_the_preview();
    connector_arguments_open_the_project_and_file();

    // 模块默认关闭：状态栏上没有连接的按钮，命令不可用，按下也不打开面板。
    paint(&mut app);
    let listed = |app: &App| {
        (app.hits.status.iter()).any(|(_, item)| *item == crate::app::StatusItem::Remote)
    };
    assert!(!listed(&app));
    assert!(!app.action_available(Action::RemoteConnect));
    assert!(!app.run_action(Action::RemoteConnect));
    assert!(!app.overlays.picker.open);
    app.config.remote_enabled = Some(true);
    assert!(app.run_action(Action::RemoteConnect));
    assert!(app.overlays.picker.open && app.overlays.picker.remote.is_some());
    app.close_picker();

    // 模块开着时，状态栏上终端开关的左边有连接的按钮，点击打开面板。
    paint(&mut app);
    let remote_button = crate::app::StatusItem::Remote;
    assert!(
        app.hits
            .status
            .iter()
            .any(|(_, item)| *item == remote_button)
    );
    app.open_status_menu(remote_button);
    assert!(app.overlays.picker.open && app.overlays.picker.remote.is_some());
    app.close_picker();

    // 开始页上也有连接的入口，打开的是同一个面板。
    paint(&mut app);
    assert!((app.hits.start.iter()).any(|(_, action)| *action == StartAction::Remote));
    app.run_start_action(StartAction::Remote);
    assert!(app.overlays.picker.open && app.overlays.picker.remote.is_some());
    // 命令直接打开 Connector；没有令牌时，唯一入口是凭据对话框。
    assert!(matches!(
        app.overlays.picker.remote.as_ref().unwrap().stage,
        Stage::Connector(_)
    ));
    app.overlays.picker.remote.as_mut().unwrap().stage = Stage::Connector(Discovery::NoToken);
    app.picker_refresh();
    assert_eq!(
        titles(&app),
        [winc_i18n::t!("workspace-connector-set-token")]
    );
    app.picker_accept();
    assert_eq!(
        app.overlays.form_dialog.as_ref().unwrap().kind,
        FormKind::ConnectorToken { remove: false }
    );
    app.close_form_dialog();
    app.open_remote_picker();
    {
        use crate::app::input::context_menu::{MenuCommand, MenuEntry, project_menu};
        let entry = MenuEntry::Item(MenuCommand::RemoteConnect, true);
        assert!(!project_menu(0, None, false, 0, false, false).contains(&entry));
        assert!(project_menu(0, None, false, 0, true, false).contains(&entry));
    }

    let target = loopback("app-remote-open");
    let link = dir.with_extension("link");
    list_machine(&mut app, &target);
    typed(&mut app, "not-a-listed-machine");
    assert!(titles(&app).is_empty());
    app.picker_accept();
    assert!(app.overlays.picker.open && app.notices.is_empty());
    app.overlays.picker.input.set_text("");
    app.picker_refresh();
    app.picker_accept();
    assert_eq!(app.remote_picker_host(), Some("app-remote-open"));
    assert!(app.remote_picker_back());
    assert!(app.remote_picker_host().is_none() && !app.remote_picker_back());
    list_machine(&mut app, &target);
    app.picker_accept();
    assert_eq!(titles(&app)[0], "打开此目录");
    // 输入路径：到 `/` 为止的部分是要进入的目录，之后的用来筛选。
    typed(&mut app, &format!("{}/", link.display()));
    assert_eq!(app.overlays.picker.input.text(), "");
    assert_eq!(titles(&app), ["打开此目录", "..", "src"]);
    typed(&mut app, "sr");
    assert_eq!(titles(&app), ["src"]);
    typed(&mut app, "x");
    assert!(titles(&app).is_empty());
    assert!(
        app.remote_picker_message()
            .is_some_and(|text| text.contains("无匹配"))
    );
    app.edit_field(|field| field.delete(crate::field::Unit::Char, false));
    // `⇥` 进入选中的目录；输入为空时 `⌫` 回到上级。以 `.` 开头的目录输入 `.` 才列出。
    use winit::keyboard::{Key, NamedKey};
    assert!(app.remote_picker_key(&Key::Named(NamedKey::Tab)));
    assert_eq!(titles(&app), ["打开此目录", ".."]);
    assert!(app.remote_picker_key(&Key::Named(NamedKey::Backspace)));
    assert_eq!(titles(&app), ["打开此目录", "..", "src"]);
    if repository {
        typed(&mut app, ".");
        assert_eq!(titles(&app), [".git"]);
        app.edit_field(|field| field.delete(crate::field::Unit::Char, false));
    }
    // 回车执行选中的一行：第一行是打开此目录。经符号链接走到的目录按远端的真实路径打开。
    app.picker_accept();
    assert!(!app.overlays.picker.open);
    let root = winc_backend::virtual_path(&target, dir.as_os_str().as_bytes());
    assert_eq!(app.editor.root(), Some(root.as_path()));
    assert!(app.notices.is_empty(), "{:?}", app.notices.text());
    let names: Vec<_> = (app.editor.workspace.as_ref().unwrap().rows().iter())
        .map(|entry| entry.name.clone())
        .collect();
    assert!(names.iter().any(|name| name == "src"), "{names:?}");
    assert!(names.iter().any(|name| name == "a.txt"), "{names:?}");

    // 仓库由后台查找，状态经连接上的 `git` 读取：尚未提交的文件都是未跟踪的。
    if repository {
        assert_eq!(app.git.root.as_deref(), Some(root.as_path()));
        assert!(app.git.status.is_some(), "没有读到仓库的状态");
    }

    // 其中的文件经连接读取。
    app.open_path(&root.join("src/main.rs"));
    let doc = app.editor.active().unwrap();
    assert_eq!(
        doc.path.as_deref(),
        Some(root.join("src/main.rs").as_path())
    );
    assert!(doc.text().rope().unwrap().to_string().contains("println!"));
    // 格式化在那台主机上进行：工具按名字在那里查找，内容经标准输入送去；本机的环境不带过去。
    let shown = |app: &App| app.editor.active().unwrap().text_range(0, usize::MAX);
    let before = shown(&app).unwrap();
    let command = "tr a-z A-Z".to_owned();
    app.config
        .format_commands
        .insert("rust".to_owned(), command);
    app.format_active();
    app.wait_formatting();
    assert_eq!(shown(&app).unwrap(), before.to_uppercase());
    assert!(app.notices.is_empty(), "{:?}", app.notices.text());
    // 那台主机上没有的工具：说明找不到。
    let missing = "winc-no-such-formatter".to_owned();
    app.config
        .format_commands
        .insert("rust".to_owned(), missing);
    app.format_active();
    app.wait_formatting();
    let notice = app.notices.take_text().unwrap();
    assert!(notice.contains("winc-no-such-formatter"), "{notice}");
    app.config.format_commands.clear();
    assert!(app.run_action(Action::Undo));
    assert_eq!(shown(&app).unwrap(), before);

    // 目录名之后标出主机；打开远端目录时才有「断开连接」。
    let name = &app.editor.workspace.as_ref().unwrap().name;
    assert_eq!(name, "remote-open [Connector: app-remote-open]");
    assert!(app.action_available(Action::RemoteDisconnect));

    // 展开子目录：内容由后台读取后换入。
    let src = row_of(&app, "src");
    app.set_dir_expanded(src, Some(true));
    assert_eq!(row_of(&app, "main.rs"), src + 1);

    // 编辑后保存：内容经连接写到远端。
    let doc = app.editor.active_mut().unwrap();
    doc.apply(winc_core::edit::replace_selection(
        doc.text().rope().unwrap(),
        winc_core::Selection::point(0),
        "// remote\n",
        winc_core::EditKind::Other,
    ));
    assert!(app.run_action(Action::Save));
    let saved = std::fs::read_to_string(dir.join("src/main.rs")).unwrap();
    assert!(saved.starts_with("// remote\n"), "{saved}");
    assert!(!app.editor.active().unwrap().is_dirty());

    // 其他程序在远端新建了文件，窗口重新获得焦点：文件树重读后出现，已展开的目录保持展开。
    std::fs::write(dir.join("src/new.rs"), "").unwrap();
    app.check_disk();
    assert_eq!(row_of(&app, "new.rs"), src + 2);
    assert_eq!(row_of(&app, "main.rs"), src + 1);

    // 文件树中的操作在后台执行，完成后文件树随之更新。新建：
    let new_input = |dir: &Path, name: &str| crate::app::workspace::tree::NameInput {
        dir: dir.to_path_buf(),
        kind: winc_editor::EntryKind::File,
        index: 0,
        depth: 0,
        field: {
            let mut field = crate::app::TextField::default();
            field.set_text(name);
            field
        },
        error: None,
        rename: None,
        contents: None,
    };
    app.panels.name_input = Some(new_input(&root.join("src"), "made.rs"));
    app.submit_name_input();
    assert!(dir.join("src/made.rs").is_file());
    assert!(app.panels.name_input.is_none());
    let made = row_of(&app, "made.rs");
    assert_eq!(app.editor.workspace.as_ref().unwrap().selected, Some(made));
    // 同名的再建一次：原因显示在输入行上。
    app.panels.name_input = Some(new_input(&root.join("src"), "made.rs"));
    app.submit_name_input();
    assert!(
        app.panels
            .name_input
            .as_ref()
            .is_some_and(|entry| entry.error.is_some())
    );
    app.close_name_input();

    // 改名：已打开的文档换成新路径。
    let mut rename = new_input(&root.join("src"), "renamed.rs");
    rename.rename = Some((root.join("src/made.rs"), false));
    app.submit_rename(rename);
    assert!(dir.join("src/renamed.rs").is_file() && !dir.join("src/made.rs").exists());
    row_of(&app, "renamed.rs");
    assert!((app.editor.documents.iter()).any(|d| d.path == Some(root.join("src/renamed.rs"))));

    // 移动到根目录，再删除：远端没有废纸篓，直接删除。
    app.move_entries(&[root.join("src/renamed.rs")], &root);
    assert!(dir.join("renamed.rs").is_file() && !dir.join("src/renamed.rs").exists());
    row_of(&app, "renamed.rs");
    std::fs::create_dir_all(dir.join("old/deep")).unwrap();
    std::fs::write(dir.join("old/deep/x"), "").unwrap();
    app.delete_entries(&[root.join("renamed.rs"), root.join("old")], true);
    assert!(!dir.join("renamed.rs").exists() && !dir.join("old").exists());
    assert!(app.notices.is_empty(), "{:?}", app.notices.text());

    // 本机的文件和目录拖进远端的文件树：内容传到那台主机上；远端的文件也能复制回本机。
    let near = sample_folder("remote-near").canonicalize().unwrap();
    std::fs::create_dir_all(near.join("kit/inner")).unwrap();
    std::fs::write(near.join("kit/inner/tool.txt"), "from here").unwrap();
    app.copy_entries_into(vec![near.join("kit")], root.clone());
    assert_eq!(
        std::fs::read(dir.join("kit/inner/tool.txt")).unwrap(),
        b"from here"
    );
    assert!(app.notices.is_empty(), "{:?}", app.notices.text());
    row_of(&app, "kit");
    let from = root.join("kit/inner/tool.txt");
    let back = remote::allow_blocking(|| {
        winc_editor::copy_entry(&near, &from, &near, &Default::default())
    })
    .unwrap();
    assert_eq!(std::fs::read(back).unwrap(), b"from here");

    // 目录不存在：连接保留，提示找不到，从仍然存在的最近一级上级目录开始选择别的目录；已打开的
    // 目录不变。
    let browsing = |app: &App| match app.overlays.picker.remote.as_ref().map(|list| &list.stage) {
        Some(crate::app::remote::picker::Stage::Browse { dir, .. }) => Some(dir.clone()),
        _ => None,
    };
    let local = dir.display().to_string();
    app.reopen_remote(&root.join("gone/inner"));
    let notice = app.notices.take_text().unwrap();
    assert!(
        notice.starts_with("未找到「") && notice.contains("/gone/inner"),
        "{notice}"
    );
    assert!(!notice.contains("最近列表"), "{notice}");
    assert_eq!(browsing(&app), Some(local.clone()));
    assert!(remote::is_connected(&target));
    assert_eq!(app.editor.root(), Some(root.as_path()));
    app.close_picker();
    // 最近列表中远端的目录经同一流程打开，不在界面线程上判断它是否存在；本机的目录不经此处。
    assert!(app.state.recent.contains(&root));
    assert!(app.reopen_remote(&root));
    assert!(app.notices.is_empty(), "{:?}", app.notices.text());
    assert_eq!(app.editor.root(), Some(root.as_path()));
    assert!(!app.reopen_remote(&dir));

    // 最近列表中的远端目录已被删除：移出最近列表，连接保留，从它的上级目录开始选择。
    let old = dir.join("old");
    std::fs::create_dir(&old).unwrap();
    let old = winc_backend::virtual_path(&target, old.as_os_str().as_bytes());
    assert!(app.reopen_remote(&old));
    assert_eq!(app.editor.root(), Some(old.as_path()));
    assert!(app.reopen_remote(&root));
    assert!(app.state.recent.contains(&old));
    std::fs::remove_dir(dir.join("old")).unwrap();
    assert!(app.reopen_remote(&old));
    let notice = app.notices.take_text().unwrap();
    assert!(notice.contains("已从最近列表中移除"), "{notice}");
    assert!(!app.state.recent.contains(&old));
    assert_eq!(browsing(&app), Some(local.clone()));
    assert!(remote::is_connected(&target));
    assert_eq!(app.editor.root(), Some(root.as_path()));
    app.close_picker();

    // 连接中断（这里由本程序断开来模拟）：窗口重新获得焦点时提示一次，按钮重新连接。
    remote::disconnect(&target);
    app.check_disk();
    let notice = app.notices.text().map(str::to_owned).unwrap();
    assert!(notice.contains("连接已断开"), "{notice}");
    assert_eq!(
        app.notices.action().cloned(),
        Some(crate::app::NoticeAction::Reconnect(root.clone()))
    );
    // 目录仍然打开，文件树保持原样。
    assert_eq!(app.editor.root(), Some(root.as_path()));
    row_of(&app, "src");
    app.notices.clear();
    app.check_disk();
    assert!(app.notices.is_empty());
    let target = loopback("app-remote-open");
    app.run_top_notice_action();
    assert!(app.notices.is_empty(), "{:?}", app.notices.text());
    std::fs::write(dir.join("after.txt"), "").unwrap();
    app.check_disk();
    row_of(&app, "after.txt");

    // 断开连接：关闭目录并断开，不弹出连接中断的提示；之后经最近列表重新连接。
    assert!(app.run_action(Action::RemoteDisconnect));
    assert_eq!(app.editor.root(), None);
    assert!(!remote::is_connected(&target));
    assert!(app.notices.is_empty(), "{:?}", app.notices.text());
    assert!(!app.action_available(Action::RemoteDisconnect));
    let target = loopback("app-remote-open");
    assert!(app.reopen_remote(&root));
    assert_eq!(app.editor.root(), Some(root.as_path()));

    // 关闭模块：连接断开。此后最近列表中的该目录不会被当作已删除的目录移除，而是提示原因。
    app.config.remote_enabled = Some(false);
    app.stop_remote();
    assert!(!remote::is_connected(&target));
    assert!(app.reopen_remote(&root));
    let notice = app.notices.take_text().unwrap();
    assert!(notice.contains("远程模块未启用"), "{notice}");

    // 重新启用后需要重新连接；测试环境中没有可上传的服务程序，在访问网关之前失败。
    app.config.remote_enabled = Some(true);
    assert!(app.reopen_remote(&root));
    let notice = app.notices.take_text().unwrap();
    assert!(notice.contains("缺少远端服务程序"), "{notice}");
    assert!(app.state.recent.contains(&root));

    local_only_actions_are_not_offered_on_a_remote_host();
    files_copied_in_a_remote_tree_are_pasted_there();
    remote_items_download_to_this_computer();
    project::remote_folders_are_added_and_saved_as_a_project();
    project::remote_project_files_open_over_the_connection();
}

/// 截图：开始页、主机面板、目录面板（浏览与筛选）和打开远端目录后的窗口。
#[test]
#[ignore = "截图，手动运行"]
fn shoot_remote_picker() {
    let dir = sample_folder("remote-shots").canonicalize().unwrap();
    for name in ["docs", "scripts", "tests", ".config"] {
        std::fs::create_dir_all(dir.join(name)).unwrap();
    }
    // 状态栏：浅色主题下终端开关左边的连接按钮。
    let mut light = blank_app(false);
    light.config.remote_enabled = Some(true);
    light.config.terminal_enabled = Some(true);
    shoot(&mut light, "remote-status-light");

    let mut app = blank_app(true);
    app.config.remote_enabled = Some(true);
    app.config.terminal_enabled = Some(true);
    remote::forbid_blocking();
    shoot(&mut app, "remote-start");

    let target = loopback("devbox");
    app.open_remote_picker();
    list_machine(&mut app, &target);
    shoot(&mut app, "remote-hosts");
    app.picker_accept();
    typed(&mut app, &format!("{}/", dir.display()));
    shoot(&mut app, "remote-browse");
    typed(&mut app, "s");
    shoot(&mut app, "remote-browse-filter");
    typed(&mut app, "zzz");
    shoot(&mut app, "remote-browse-none");
    for _ in 0..4 {
        app.edit_field(|field| field.delete(crate::field::Unit::Char, false));
    }
    app.picker_accept();
    shoot(&mut app, "remote-workspace");
    // 连接时右上角的提示带「取消」。
    app.pin_notice(
        crate::app::NoticeKey::Connect,
        "正在向 devbox 安装服务程序…",
        crate::app::NoticeAction::CancelConnect,
    );
    shoot(&mut app, "remote-notice");
    remote::disconnect(&target);
}

#[test]
fn a_long_copy_shows_its_progress_and_can_be_cancelled() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use crate::app::NoticeAction;

    let dir = sample_folder("copy-progress").canonicalize().unwrap();
    std::fs::write(dir.join("big.bin"), vec![0u8; 3 << 20]).unwrap();
    let mut app = blank_app(false);
    let copying = Arc::new(winc_editor::Copying::default());
    winc_editor::copy_entry(&dir, &dir.join("big.bin"), &dir, &copying).unwrap();
    app.panels.tree.copies.track(Arc::clone(&copying), false);

    // 右上角正显示着别的提示：进度显示在该提示上方，两条同时显示；之后的进度原地更新。
    app.notify(crate::app::NoticeKind::Info, "别的提示");
    let now = Instant::now() + Duration::from_secs(1);
    assert!(app.copy_tick(now).is_some_and(|next| next > now));
    assert_eq!(
        app.notices.action().cloned(),
        Some(NoticeAction::CancelCopy)
    );
    assert_eq!(
        app.notices.text(),
        Some("正在复制「big.bin」… 3.0 MB / 3.0 MB")
    );
    let now = now + Duration::from_secs(2);
    app.copy_tick(now);
    assert_eq!(app.notices.cards().len(), 2);
    app.close_notice(app.notices.cards()[1].id);
    shoot(&mut app, "copy-progress");

    // 「取消」：复制收到取消，提示收起，不再显示进度；复制结束时说明已取消。
    app.run_top_notice_action();
    assert!(copying.is_cancelled() && app.notices.is_empty());
    assert!(app.copy_tick(now + Duration::from_secs(5)).is_none());
    assert!(app.copy_finished(&copying));
    assert_eq!(app.status.message.as_deref(), Some("已取消复制"));

    // 没有被取消的复制结束时收起它的进度。
    let copying = Arc::new(winc_editor::Copying::default());
    app.panels.tree.copies.track(Arc::clone(&copying), false);
    app.clear_flash();
    app.copy_tick(now + Duration::from_secs(9));
    assert_eq!(
        app.notices.action().cloned(),
        Some(NoticeAction::CancelCopy)
    );
    assert!(!app.copy_finished(&copying));
    assert!(app.notices.is_empty() && app.status.message.is_none());

    // 下载的进度和取消说下载。
    let copying = Arc::new(winc_editor::Copying::default());
    winc_editor::copy_entry(&dir, &dir.join("big.bin"), &dir, &copying).unwrap();
    app.panels.tree.copies.track(Arc::clone(&copying), true);
    app.copy_tick(now + Duration::from_secs(20));
    assert_eq!(
        app.notices.text(),
        Some("正在下载「big.bin」… 3.0 MB / 3.0 MB")
    );
    app.run_top_notice_action();
    assert!(app.copy_finished(&copying));
    assert_eq!(app.status.message.as_deref(), Some("已取消下载"));
}

/// 模拟 Connector 的标准输入：每段至多 64 KiB，下一段或 flush 都要等上一段的确认。
/// 标准输出仍是本机管道。这里测量的是请求的等待，不模拟下载带宽或界面线程的并发。
struct Delayed {
    pipe: std::io::PipeWriter,
    delay: Duration,
    ready: Instant,
    writes: Arc<std::sync::atomic::AtomicU64>,
}

impl std::io::Write for Delayed {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.flush()?;
        let n = data.len().min(64 << 10);
        self.pipe.write_all(&data[..n])?;
        self.writes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.ready = Instant::now() + self.delay;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::thread::sleep(self.ready.saturating_duration_since(Instant::now()));
        Ok(())
    }
}

/// 往返延迟为 `delay` 的进程内连接和已发出的消息计数。
fn slow_loopback(
    name: &str,
    delay: Duration,
) -> (winc_backend::Target, Arc<std::sync::atomic::AtomicU64>) {
    let (requests, to_server) = std::io::pipe().unwrap();
    let (replies, from_server) = std::io::pipe().unwrap();
    std::thread::spawn(move || {
        let _ = remote::serve(requests, from_server);
    });
    let target = winc_backend::Target::connector(name).unwrap();
    let writes = Arc::new(std::sync::atomic::AtomicU64::default());
    let delayed = Delayed {
        pipe: to_server,
        delay,
        ready: Instant::now(),
        writes: writes.clone(),
    };
    let connection = remote::Connection::over(replies, delayed).unwrap();
    remote::register(target.clone(), connection);
    (target, writes)
}

/// 测量：各项常用操作各发出多少个请求，以及在 250 毫秒的往返延迟下各用多久。
#[test]
#[ignore = "测量，手动运行"]
fn measure_remote_round_trips() {
    let dir = sample_folder("remote-trips").canonicalize().unwrap();
    std::fs::create_dir_all(dir.join("src/deep/er")).unwrap();
    std::fs::write(dir.join("src/deep/er/x.rs"), "fn x() {}\n").unwrap();
    let git = |args: &[&str]| {
        let run = std::process::Command::new("git")
            .args(args)
            .current_dir(&dir)
            .output();
        run.is_ok_and(|output| output.status.success())
    };
    let _ = git(&["init", "-q"])
        && git(&["add", "."])
        && git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "init",
        ]);
    let (target, writes) = slow_loopback("trips", Duration::from_millis(250));
    let root = winc_backend::virtual_path(&target, dir.as_os_str().as_bytes());
    let mut app = blank_app(false);
    app.config.remote_enabled = Some(true);
    app.config.git_enabled = Some(true);
    remote::forbid_blocking();
    let messages = || writes.load(std::sync::atomic::Ordering::Relaxed);
    let mut last = remote::requests(&target);
    let mut sent = messages();
    let mut clock = std::time::Instant::now();
    let mut step = |what: &str| {
        let now = remote::requests(&target);
        let spent = clock.elapsed().as_secs_f32();
        eprintln!(
            "TRIPS {:>3} 个请求 {:>3} 条消息 {spent:>5.2} 秒  {what}",
            now - last,
            messages() - sent
        );
        sent = messages();
        (last, clock) = (now, std::time::Instant::now());
    };
    app.open_folder(&root);
    step("打开目录（含仓库查找与状态）");
    let src = row_of(&app, "src");
    app.set_dir_expanded(src, Some(true));
    step("展开一个目录");
    app.open_path(&root.join("src/main.rs"));
    step("打开一个文件（两层目录）");
    app.open_path(&root.join("src/deep/er/x.rs"));
    step("打开一个文件（四层目录）");
    app.start_new_entry(false);
    typed(&mut app, "new.rs");
    app.submit_name_input();
    step("新建文件（独占创建与后台刷新合计）");
    let doc = app.editor.active_mut().unwrap();
    doc.apply(winc_core::edit::replace_selection(
        doc.text().rope().unwrap(),
        winc_core::Selection::point(0),
        "// x\n",
        winc_core::EditKind::Other,
    ));
    assert!(app.run_action(Action::Save));
    step("保存");
    app.check_disk();
    step("窗口重新获得焦点");
    remote::disconnect(&target);
}

/// 命令行上的 `connector://` 参数：模块关闭时提示原因；开启时连接、打开项目目录，再打开文件并跳到
/// 指定位置。目录已经开着时不再连接，直接打开文件。
///
/// 由 [`a_folder_on_a_connected_host_opens_as_the_workspace`] 调用，原因同
/// [`folders_on_a_remote_host_are_not_taken_for_files`]。
fn connector_arguments_open_the_project_and_file() {
    let dir = search_folder("remote-cli").canonicalize().unwrap();
    let target = loopback("app-remote-cli");
    let url = |path: &Path, suffix: &str| {
        let path = path.to_str().unwrap().replace(' ', "%20");
        std::ffi::OsString::from(format!("connector://app-remote-cli{path}{suffix}"))
    };
    let main = dir.join("src/main.rs");
    let parsed = crate::cli::parse([url(&dir, ""), url(&main, ":2:5")]).unwrap();
    let open = crate::cli::remote_open(&parsed.targets).unwrap();
    let root = winc_backend::virtual_path(&target, dir.as_os_str().as_bytes());

    let mut app = blank_app(false);
    app.open_remote(open.clone());
    let notice = app.notices.take_text().unwrap();
    assert!(notice.contains("远程模块未启用"), "{notice}");
    assert!(app.editor.root().is_none());

    app.config.remote_enabled = Some(true);
    remote::forbid_blocking();
    app.open_remote(open);
    assert_eq!(app.editor.root(), Some(root.as_path()));
    let caret = |app: &App| {
        let doc = app.editor.active().unwrap();
        let head = doc.selection.head;
        (doc.path.clone().unwrap(), doc.text().pos_to_line_col(head))
    };
    assert_eq!(caret(&app), (root.join("src/main.rs"), (1, 4)));

    let config = dir.join("src/config.rs");
    let parsed = crate::cli::parse([url(&dir, ""), url(&config, ":3")]).unwrap();
    app.open_remote(crate::cli::remote_open(&parsed.targets).unwrap());
    assert_eq!(caret(&app), (root.join("src/config.rs"), (2, 0)));
    remote::disconnect(&target);
}

/// 回归：界面线程不能读取远端的目录，状态栏路径的目录菜单只有一行读取失败的说明。
///
/// 由 [`a_folder_on_a_connected_host_opens_as_the_workspace`] 调用，原因同
/// [`folders_on_a_remote_host_are_not_taken_for_files`]。
fn crumb_menus_on_a_remote_host_list_the_folder() {
    use crate::app::{PopupRow, folder_level};
    use winit::keyboard::{Key, NamedKey};
    let dir = search_folder("remote-crumbs").canonicalize().unwrap();
    let target = loopback("app-remote-crumbs");
    let root = winc_backend::virtual_path(&target, dir.as_os_str().as_bytes());
    let file = root.join("src/main.rs");
    let mut app = blank_app(false);
    app.config.remote_enabled = Some(true);
    remote::forbid_blocking();
    app.open_folder(&root);
    app.open_path(&file);
    paint(&mut app);

    // 尚未读取的远端目录只有一行说明，不在界面线程上读取。
    let level = folder_level(&root);
    assert_eq!(level.loading, Some((root.clone(), false)));
    assert_eq!(level.rows.len(), 1);

    // 第 `level` 级菜单中各个文件和目录的名字。
    let names = |app: &App, level: usize| -> Vec<String> {
        let rows = &app.popup().unwrap().levels[level].rows;
        let name = |row: &PopupRow| match row {
            PopupRow::Entry { name, .. } => Some(name.clone()),
            _ => None,
        };
        rows.iter().filter_map(name).collect()
    };
    app.open_crumb_menu(0);
    let listed = names(&app, 0);
    assert_eq!(listed[0], "src");
    assert!(listed.contains(&"Cargo.toml".to_owned()), "{listed:?}");
    // 展开子目录同样在后台读取。
    let menu = app.overlays.context_menu.as_mut().unwrap();
    menu.popup.as_mut().unwrap().levels[0].hover = Some(0);
    assert!(app.popup_logical_key(&Key::Named(NamedKey::ArrowRight)));
    assert_eq!(names(&app, 1), ["config.rs", "main.rs"]);
    remote::disconnect(&target);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 远端目录按文件树中已知的种类打开和搜索，不在界面线程上访问远端。
///
/// 由 [`a_folder_on_a_connected_host_opens_as_the_workspace`] 调用：已连接的主机是进程内共有的
/// 状态，另起一个测试会与它列出主机的检查相互干扰。
fn folders_on_a_remote_host_are_not_taken_for_files() {
    let dir = search_folder("remote-folders").canonicalize().unwrap();
    std::fs::create_dir_all(dir.join("src/deep")).unwrap();
    std::fs::write(dir.join("src/deep/a.rs"), "fn a() {}\n").unwrap();
    let target = loopback("app-remote-folders");
    let root = winc_backend::virtual_path(&target, dir.as_os_str().as_bytes());
    let mut app = blank_app(false);
    app.config.remote_enabled = Some(true);
    remote::forbid_blocking();
    app.open_folder(&root);
    let src = row_of(&app, "src");
    app.set_dir_expanded(src, Some(true));
    assert!(
        !winc_backend::fs::is_dir(root.join("src")),
        "界面线程上查不到"
    );
    assert_eq!(app.known_folder(&root), Some(true));
    assert_eq!(app.known_folder(&root.join("src/deep")), Some(true));
    assert_eq!(app.known_folder(&root.join("src/main.rs")), Some(false));

    // 在目录中查找：范围是这个目录，不是它的上一级。
    app.find_in_folder(&root.join("src"));
    assert_eq!(app.panels.global.include.text(), "./src");
    app.find_in_folder(&root.join("src/deep"));
    assert_eq!(app.panels.global.include.text(), "./src/deep");
    app.find_in_folder(&root.join("src/main.rs"));
    assert_eq!(app.panels.global.include.text(), "./src");

    // 打开之前的检查：远端的文件无法查询时仍然打开，由读取报告结果；目录不当作文件。
    assert!(app.may_be_file(&root.join("src/main.rs")));
    assert!(app.may_be_file(&root.join("src/deep/unlisted.rs")));
    assert!(!app.may_be_file(&root.join("src")));
    assert!(app.may_exist(&root.join("Cargo.toml")));
    // 重新打开关闭的标签：远端的文件不被当作已经不存在而跳过。
    app.open_path(&root.join("src/main.rs"));
    let count = app.editor.documents.len();
    app.close_tab(app.editor.active.unwrap());
    assert_eq!(app.editor.documents.len(), count - 1);
    app.reopen_closed();
    assert_eq!(app.editor.documents.len(), count);
    let reopened = app.editor.active().unwrap();
    assert_eq!(
        reopened.path.as_deref(),
        Some(root.join("src/main.rs").as_path())
    );
    // 现场里记下远端的标签，下次打开时恢复。
    assert!(app.session_tab(reopened).is_some());
    remote::disconnect(&target);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 远端主机上的 PDF 读进内存后打开，读出各页和目录。由
/// [`a_folder_on_a_connected_host_opens_as_the_workspace`] 调用，原因同
/// [`folders_on_a_remote_host_are_not_taken_for_files`]。
///
/// 回归：远端主机上的 PDF 提示「不是有效的 PDF 文件」。
#[cfg(target_os = "macos")]
fn pdfs_on_a_remote_host_open_in_the_preview() {
    let dir = sample_folder("remote-pdf").canonicalize().unwrap();
    let pdf = super::preview::outlined_pdf(3, &[("第一章", 0, 1, 700)]);
    std::fs::write(dir.join("手册.pdf"), pdf).unwrap();
    let target = loopback("app-remote-pdf");
    let root = winc_backend::virtual_path(&target, dir.as_os_str().as_bytes());
    let mut app = blank_app(false);
    app.config.remote_enabled = Some(true);
    app.open_folder(&root);
    app.open_path(&root.join("手册.pdf"));
    for _ in 0..3 {
        paint(&mut app);
        app.wait_for_pdf();
    }
    let pages = app.preview.pdf.pages.clone().expect("已打开");
    assert_eq!(pages.map(|pages| pages.len()), Ok(3));
    let outline = app.preview.pdf.outline.clone().expect("已读出目录");
    assert_eq!(
        outline.first().map(|item| item.title.as_str()),
        Some("第一章")
    );
    remote::disconnect(&target);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 远端工作区不提供只能在本机执行的动作：菜单中不列出，浏览器按钮不出现；从快捷键、命令面板
/// 执行时说明原因，不显示系统的错误码。由 [`a_folder_on_a_connected_host_opens_as_the_workspace`]
/// 调用，原因同 [`folders_on_a_remote_host_are_not_taken_for_files`]。
fn local_only_actions_are_not_offered_on_a_remote_host() {
    use crate::app::input::context_menu::{MenuCommand, MenuEntry, MenuTarget};

    let dir = search_folder("remote-local-only").canonicalize().unwrap();
    std::fs::write(dir.join("page.html"), "<p>hi</p>\n").unwrap();
    let target = loopback("app-remote-local-only");
    let root = winc_backend::virtual_path(&target, dir.as_os_str().as_bytes());
    let mut app = blank_app(false);
    app.config.remote_enabled = Some(true);
    app.open_folder(&root);
    let file = root.join("src/main.rs");

    let listed = |app: &mut App, target: MenuTarget| -> Vec<MenuCommand> {
        app.open_context_menu(target, (10.0, 10.0));
        let menu = app.overlays.context_menu.take().unwrap();
        (menu.entries.into_iter())
            .filter_map(|entry| match entry {
                MenuEntry::Item(command, _) => Some(command),
                _ => None,
            })
            .collect()
    };
    // Connector 不提供终端，本机的文件管理器也不能直接打开远端文件。
    for terminal in [false, true] {
        app.config.terminal_enabled = Some(terminal);
        let tree = listed(&mut app, MenuTarget::Tree(Some(file.clone())));
        assert!(!tree.contains(&MenuCommand::Reveal), "{tree:?}");
        assert!(!tree.contains(&MenuCommand::OpenInTerminal));
        assert!(tree.contains(&MenuCommand::CopyPath) && tree.contains(&MenuCommand::NewFile));
        let blank = listed(&mut app, MenuTarget::Tree(None));
        assert!(!blank.contains(&MenuCommand::Reveal), "{blank:?}");
        assert!(!blank.contains(&MenuCommand::OpenInTerminal));
    }
    app.config.terminal_enabled = Some(false);
    let changed = listed(&mut app, MenuTarget::CommitFile(file.clone()));
    assert!(!changed.contains(&MenuCommand::Reveal), "{changed:?}");
    assert!(changed.contains(&MenuCommand::GitOpenFile));
    let places = app.location_row_menu(&root, None);
    assert!(!places.contains(&MenuEntry::Item(MenuCommand::LocationReveal, true)));
    // 本机的文件不受影响。
    let local = listed(&mut app, MenuTarget::Tree(Some(dir.join("src/main.rs"))));
    assert!(local.contains(&MenuCommand::Reveal) && local.contains(&MenuCommand::OpenInTerminal));
    let places = app.location_row_menu(&dir, None);
    assert!(places.contains(&MenuEntry::Item(MenuCommand::LocationReveal, true)));

    // 快捷键和命令面板仍能到达这些动作：说明原因（以及可以怎样把挂载在本机的目录对应起来）。
    app.reveal_in_file_manager(&file);
    let notice = app.notices.take_text();
    assert_eq!(
        notice.as_deref(),
        Some(winc_i18n::t!("workspace-remote-reveal-unmapped"))
    );

    // 远端的目录挂载在本机（`remote.localFolders`，这里用同一个目录代替挂载点）：「在文件管理器
    // 中显示」重新列出，作用于本机上的那一份，不再提示；挂载点之外的文件仍不列出。
    let mount = format!("{}:{}/src", target.as_str(), dir.display());
    let local = dir.join("src").display().to_string();
    app.config.remote_local_folders.insert(mount, local);
    assert_eq!(app.local_folder(&file), Some(dir.join("src/main.rs")));
    let tree = listed(&mut app, MenuTarget::Tree(Some(file.clone())));
    assert!(tree.contains(&MenuCommand::Reveal), "{tree:?}");
    let outside = listed(&mut app, MenuTarget::Tree(Some(root.join("page.html"))));
    assert!(!outside.contains(&MenuCommand::Reveal), "{outside:?}");
    app.reveal_in_file_manager(&file);
    assert!(app.notices.is_empty(), "{:?}", app.notices.text());
    app.config.remote_local_folders.clear();
    app.open_in_terminal(Some(&file));
    assert_eq!(
        app.status.message.as_deref(),
        Some(winc_i18n::t!("terminal-connector-unsupported"))
    );
    assert!(app.opened_terminal.is_none() && app.terminal.want.is_empty());

    // 远端的目录没有运行配置：按钮不显示，命令说明原因，不在本机新建配置文件。
    app.config.terminal_enabled = Some(true);
    for action in [Action::RunConfiguration, Action::EditRunConfigurations] {
        app.run_action(action);
        let notice = app.notices.take_text();
        assert_eq!(
            notice.as_deref(),
            Some(winc_i18n::t!("terminal-run-remote"))
        );
    }
    assert!(app.run.list.is_empty());
    assert!(!dir.join(".winc").exists());
    app.config.terminal_enabled = Some(false);

    // 远端的网页文件没有「在浏览器中打开」；本机的有。
    app.open_path(&root.join("page.html"));
    assert!(app.editor.active().is_some_and(|d| d.path.is_some()));
    assert!(app.browser_page().is_none());
    app.open_path(&dir.join("page.html"));
    assert!(app.browser_page().is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

/// 远端文件树的「下载…」：文件和目录复制到本机选定的目录，重名时不覆盖，完成后可以在文件管理器
/// 中显示；目录中的特殊文件跳过并在提示中列出，单独下载特殊文件时报错。由
/// [`a_folder_on_a_connected_host_opens_as_the_workspace`] 调用，原因同
/// [`folders_on_a_remote_host_are_not_taken_for_files`]。
fn remote_items_download_to_this_computer() {
    let dir = search_folder("remote-download").canonicalize().unwrap();
    std::fs::write(dir.join("notes.txt"), "note\n").unwrap();
    std::fs::write(dir.join("50%.txt"), "half\n").unwrap();
    std::fs::create_dir_all(dir.join("kit/inner")).unwrap();
    std::fs::write(dir.join("kit/inner/tool.txt"), "tool\n").unwrap();
    let fifo = std::process::Command::new("mkfifo")
        .arg(dir.join("kit/pipe"))
        .status();
    assert!(fifo.unwrap().success());
    let here = sample_folder("remote-download-here")
        .canonicalize()
        .unwrap();
    std::fs::write(here.join("notes.txt"), "mine\n").unwrap();
    let target = loopback("app-remote-download");
    let root = winc_backend::virtual_path(&target, dir.as_os_str().as_bytes());
    let mut app = blank_app(false);
    app.config.remote_enabled = Some(true);
    app.open_folder(&root);

    let items = ["notes.txt", "kit", "50%.txt"].map(|name| root.join(name));
    app.download(items.to_vec(), here.clone());
    let read = |name: &str| std::fs::read_to_string(here.join(name)).unwrap();
    assert_eq!(read("notes.txt"), "mine\n");
    assert_eq!(read("notes 副本.txt"), "note\n");
    assert_eq!(read("kit/inner/tool.txt"), "tool\n");
    assert_eq!(read("50%.txt"), "half\n");
    assert!(!here.join("kit/pipe").exists());
    assert_eq!(
        app.notices.text(),
        Some("已下载 3 项，已跳过 1 项无法下载的内容：kit/pipe（不是普通文件）")
    );
    assert_eq!(app.notices.kind(), Some(crate::app::NoticeKind::Warning));
    assert_eq!(
        app.notices.action().cloned(),
        Some(NoticeAction::Reveal(here.join("50%.txt")))
    );

    app.download(vec![root.join("kit/pipe")], here.clone());
    assert_eq!(app.notices.kind(), Some(crate::app::NoticeKind::Error));
    assert!(!here.join("pipe").exists());

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&here);
}

/// 回归（#272）：系统剪贴板的文件列表放不下远端的文件，写入失败被忽略，粘贴时用的是剪贴板里
/// 原有的内容：旧文字写成 `untitled.txt`，旧的本机文件被复制到远端，剪切永远不移动。
fn files_copied_in_a_remote_tree_are_pasted_there() {
    let dir = search_folder("remote-tree-copy").canonicalize().unwrap();
    std::fs::write(dir.join("notes.txt"), "note\n").unwrap();
    std::fs::create_dir(dir.join("into-copy")).unwrap();
    std::fs::create_dir(dir.join("into-cut")).unwrap();
    let stale = sample_folder("remote-tree-stale").join("a.txt");
    let target = loopback("app-remote-tree-copy");
    let root = winc_backend::virtual_path(&target, dir.as_os_str().as_bytes());
    let mut app = blank_app(false);
    app.config.remote_enabled = Some(true);
    app.open_folder(&root);
    let select = |app: &mut App, name: &str| {
        let row = row_of(app, name);
        app.editor.workspace.as_mut().unwrap().selected = Some(row);
    };
    let notes = root.join("notes.txt");

    // 剪贴板里原有本机的文件：复制远端的文件以后，粘贴的是远端的文件。系统剪贴板里写的是它在
    // 那台主机上的路径，粘贴到终端、聊天窗口里可以直接用。
    app.clipboard.copied_files = vec![stale.clone()];
    app.copy_entry(&notes);
    let native = dir.join("notes.txt").to_string_lossy().into_owned();
    assert_eq!(app.clipboard_text(), Some(native.clone()));
    assert_eq!(app.clipboard_files(), std::slice::from_ref(&notes));
    select(&mut app, "into-copy");
    app.paste_into_tree();
    assert_eq!(
        std::fs::read_to_string(dir.join("into-copy/notes.txt")).unwrap(),
        "note\n"
    );
    assert!(!dir.join("into-copy/a.txt").exists() && dir.join("notes.txt").exists());
    assert!(app.notices.is_empty(), "{:?}", app.notices.text());

    // 剪切：粘贴时移过去，只移一次。
    app.cut_entries(std::slice::from_ref(&notes));
    assert_eq!(
        *app.link.shared.cut_files.borrow(),
        std::slice::from_ref(&notes)
    );
    select(&mut app, "into-cut");
    app.paste_into_tree();
    assert!(dir.join("into-cut/notes.txt").exists() && !dir.join("notes.txt").exists());
    assert!(app.link.shared.cut_files.borrow().is_empty());

    // 粘贴到编辑区：非 Markdown 文档中写那台主机上的路径，不写本机的虚拟路径。
    let moved = root.join("into-cut/notes.txt");
    app.copy_entry(&moved);
    app.open_path(&root.join("src/main.rs"));
    app.focus = Focus::Editor;
    app.select(0, 0);
    app.paste();
    let text = app
        .editor
        .active()
        .unwrap()
        .text_range(0, usize::MAX)
        .unwrap();
    let native = dir
        .join("into-cut/notes.txt")
        .to_string_lossy()
        .into_owned();
    assert!(text.starts_with(&native), "{text}");

    // 复制以后剪贴板被别的内容替换（这里由本程序写入一段文字）：不再当作复制的文件。
    app.copy_entry(&moved);
    app.set_clipboard("other".into(), false);
    assert!(app.clipboard_files().is_empty());
    assert!(app.link.shared.remote_copy.borrow().is_none());

    // 本程序写入的文字与复制时写入的路径相同（例如「复制路径」）：同样不再当作复制的文件。
    app.copy_entry(&moved);
    let path = app.clipboard_text().unwrap();
    app.set_clipboard(path, false);
    assert!(app.clipboard_files().is_empty());

    // 写不进剪贴板：说明原因，上一次的剪切仍然有效。
    app.cut_entries(std::slice::from_ref(&moved));
    app.clipboard.unavailable = true;
    app.copy_entry(&root.join("src/main.rs"));
    let notice = app.notices.take_text().unwrap();
    assert!(notice.contains("无法写入系统剪贴板"), "{notice}");
    app.clipboard.unavailable = false;
    assert_eq!(app.clipboard_files(), std::slice::from_ref(&moved));
    assert_eq!(
        *app.link.shared.cut_files.borrow(),
        std::slice::from_ref(&moved)
    );

    // 剪切的远端文件粘贴到另一个窗口里本机的目录：不同主机之间不能移动，改为复制，原处的保留。
    // 两个窗口共用各窗口间的状态和系统剪贴板。
    let local = sample_folder("remote-tree-local").canonicalize().unwrap();
    let mut other = app_with(&local, false);
    other.link.shared = std::rc::Rc::clone(&app.link.shared);
    other.clipboard.copied = app.clipboard.copied.clone();
    other.paste_into_tree();
    let notice = other.notices.take_text().unwrap();
    assert!(notice.contains("不同主机之间不能移动"), "{notice}");
    assert!(local.join("notes.txt").exists() && dir.join("into-cut/notes.txt").exists());
    assert!(app.link.shared.cut_files.borrow().is_empty());
    let _ = std::fs::remove_dir_all(&local);

    remote::disconnect(&target);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(stale.parent().unwrap());
}
