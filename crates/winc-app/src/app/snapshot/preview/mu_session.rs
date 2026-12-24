//! 用临时的 mu 验证从文件树到会话标签、后台运行、批准和回放的整条路径，不访问模型。

use super::*;
use crate::app::mu::Phase;
use crate::keymap::Action;
use std::os::unix::fs::PermissionsExt;

fn wait(app: &mut App, ready: impl Fn(&App) -> bool) {
    let start = Instant::now();
    loop {
        app.poll_mu();
        if ready(app) {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(8), "Mu timeout");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn mu_runs_in_the_project_even_with_its_last_tab_closed() {
    let root = sample_folder("mu-docs");
    std::fs::create_dir(root.join(".mu")).unwrap();
    let program = root.join("mu");
    std::fs::write(&program, r###"#!/bin/sh
test "$PWD" = "$PATH" || exit 1
case "$1" in
  --help) echo jsonl;;
  new) echo second;;
  sessions) echo '[{"id":"session","title":"Review the build","updated_at":"2026-12-24T05:10:15Z"}]';;
  transcript) echo '{"user":{"text":"Review the build"}}'
    printf '%s\n' '{"assistant":"## Build report\n\nThe project uses **Cargo**."}'
    echo '{"response":{"status":"accepted","finish":"stop"}}'
    echo '{"done":{"status":"success"}}';;
  retry) test "$*" = 'retry -s session -o jsonl --automated --approve' || exit 1
    echo '{"bash":{"title":"Clean build output","command":"cargo clean","risk":"destructive"}}'
    echo '{"exit":{"code":0,"elapsed_ms":80}}'
    echo '{"assistant":"Completed."}'
    echo '{"response":{"status":"accepted","finish":"stop"}}'
    echo '{"done":{"status":"success"}}';;
  *) if [ "$2" = second ]; then
       test "$*" = '-s second -o jsonl --automated -a .mu/objects/winc-clipboard.png' || exit 1
       /bin/cp "$7" .mu/objects/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa || exit 1
       echo '{"user":{"text":"Check this image","attachments":[{"filename":"clip.png","media_type":"image/png","object":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]}}'
       echo '{"assistant":"The preview is ready."}'
       echo '{"response":{"status":"accepted","finish":"stop"}}'
       echo '{"done":{"status":"success"}}'; exit 0
     fi
    test "$*" = '-s session -o jsonl --automated' || exit 1
    read -r line; test "$line" = 'Clean the build' || exit 1
    echo '{"user":{"text":"Clean the build"}}'
    echo '{"assistant":"discard this"}'
    echo '{"response":{"status":"discarded"}}'
    echo '{"preparing":{}}'
    echo '{"response":{"status":"accepted","finish":"tool_calls"}}'
    echo '{"trap":{"title":"Clean build output","command":"cargo clean","risk":"destructive","cwd":"/work","stdin":"input"}}'
    echo '{"done":{"status":"trapped"}}'; exit 3;;
esac
"###).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut app = app_with(&root, false);
    assert!(!app.action_available(Action::NewMuSession));
    app.format.formatter =
        winc_editor::format::Formatter::with_vars(vec![("PATH".into(), root.as_os_str().into())]);
    app.detect_mu();
    wait(&mut app, App::mu_available);
    app.show_mu_sessions();
    wait(&mut app, |a| !a.mu_sessions().is_empty());
    app.press_outline(OutlineTarget::MuRow(0));
    let id = app.editor.active().unwrap().id;
    assert_eq!(app.active_mu_id(), Some("session"));
    wait(&mut app, |a| a.mu_state(id) == Phase::Idle);
    settle(&mut app);
    assert!(
        app.layout.mu_prompt.h > 0.0
            && app.preview.markdown.area.bottom() <= app.layout.mu_prompt.y
    );
    app.mu_draft_mut(id).insert("Clean the build");
    app.submit_mu();
    assert!(app.mu_close_detail(&CloseRequest::Tabs(vec![id])).is_some());
    app.remove_tabs(&[id]);
    assert!(app.any_mu_running());
    wait(&mut app, |a| a.mu_state(id) == Phase::Trapped);
    app.open_mu("session");
    settle(&mut app);
    let shown = |a: &App| {
        let laid = a.preview.markdown.layout.as_ref().unwrap();
        laid.text(0, laid.chars())
    };
    let text = shown(&app);
    assert!(
        text.contains("cargo clean") && text.contains("input") && !text.contains("discard this"),
        "{text}"
    );
    if std::env::var_os("WINC_SNAPSHOT_DIR").is_some() {
        shoot(&mut app, "mu-approval");
    }
    app.retry_mu(true);
    wait(&mut app, |a| a.mu_state(id) == Phase::Idle);
    settle(&mut app);
    assert!(shown(&app).contains("Completed."));
    if std::env::var_os("WINC_SNAPSHOT_DIR").is_some() {
        shoot(&mut app, "mu-done");
    }
    app.new_mu();
    let doc = app.editor.active().unwrap().id;
    assert_eq!(app.active_mu_id(), Some(""));
    assert!(app.session_tab(app.editor.active().unwrap()).is_none());
    app.clipboard.copied_image = winc_editor::paste::encode_png(2, 2, &[255; 16]);
    app.paste();
    app.mu_draft_mut(doc).insert("Check this image");
    assert_eq!(
        app.mu_draft(doc).unwrap().text(),
        "/attach clipboard:1\nCheck this image"
    );
    app.submit_mu();
    wait(&mut app, |a| a.mu_state(doc) != Phase::Running);
    settle(&mut app);
    assert_eq!(app.active_mu_id(), Some("second"));
    assert!(shown(&app).contains("The preview is ready."));
    assert!(!root.join(".mu/objects/winc-clipboard.png").exists());
    assert!(
        app.preview
            .markdown
            .images
            .values()
            .any(|slot| matches!(slot, crate::app::preview::markdown::ImageSlot::Ready { .. }))
    );
    std::fs::remove_dir_all(root).unwrap();
}
