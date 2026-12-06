use std::sync::{Arc, Mutex};
use std::time::Duration;

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use serde_json::{Value, json};

use crate::{SamlutPdfApp, control::ControlClient, open_worker};

fn fixture(pages: usize) -> Vec<u8> {
    let mut objects = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string()];
    let kids = (0..pages).map(|page| format!("{} 0 R", 4 + 2 * page)).collect::<Vec<_>>().join(" ");
    objects.push(format!("<< /Type /Pages /Kids [{kids}] /Count {pages} /MediaBox [0 0 200 300] >>"));
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
    for page in 0..pages {
        objects.push(format!("<< /Type /Page /Parent 2 0 R /Contents {} 0 R /Resources << /Font << /F1 3 0 R >> >> >>", 5 + 2 * page));
        let body = format!("BT /F1 24 Tf 20 150 Td (Page {}) Tj ET", page + 1);
        objects.push(format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len()));
    }
    let mut bytes = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
    }
    let xref = bytes.len();
    bytes.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for offset in offsets {
        bytes.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    bytes.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());
    bytes
}

#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
fn harness() -> (Harness<'static, SamlutPdfApp>, ControlClient) {
    let slot: Arc<Mutex<Option<ControlClient>>> = Arc::default();
    let saved = slot.clone();
    let mut harness = Harness::builder().with_size(egui::vec2(1000.0, 700.0)).build_eframe(move |creation| {
        let mut app = SamlutPdfApp::new();
        app.set_option("language", "en").expect("language preference");
        *saved.lock().expect("control-client slot") = Some(app.attach_control(&creation.egui_ctx));
        app.open_bytes("existing.pdf", None, fixture(3)).expect("existing document");
        app
    });
    harness.run_steps(3);
    (harness, slot.lock().expect("control-client slot").take().expect("control client"))
}

#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
fn request(harness: &mut Harness<'static, SamlutPdfApp>, client: &ControlClient, method: &str, params: Value) -> Value {
    let reply = client.send(method, params);
    for _ in 0..5 {
        harness.step();
        if let Ok(result) = reply.try_recv() {
            return result.expect("control request succeeded");
        }
    }
    panic!("{method} was not answered during the held prepare phase");
}

#[test]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
fn open_prepare_keeps_control_and_existing_tabs_live_until_atomic_commit() {
    let (mut harness, client) = harness();
    let (gate, started, release, finished) = open_worker::prepare_gate();
    harness.state_mut().open_prepare_gate = Some(gate);

    let path = std::env::temp_dir().join(format!("pdfcraft-open-worker-{}.pdf", std::process::id()));
    std::fs::write(&path, fixture(2)).expect("write test PDF");
    let open_reply = request(&mut harness, &client, "ui.open", json!({ "path": path.to_string_lossy() }));
    assert_eq!(open_reply["pending"], true);
    started.recv_timeout(Duration::from_secs(5)).expect("worker reached prepare barrier");

    let state = request(&mut harness, &client, "ui.state", json!({}));
    assert_eq!(state["documents"].as_array().map(Vec::len), Some(1));
    assert_eq!(state["documents"][0]["name"], "existing.pdf");
    assert_eq!(state["pending_opens"].as_array().map(Vec::len), Some(1));
    request(&mut harness, &client, "ui.command", json!({ "id": "page.insert_blank" }));
    assert_eq!(harness.state().session.get(harness.state().views[0].id).expect("existing tab").info.pages.len(), 4);
    assert_eq!(harness.state().views.len(), 1, "prepared state is not visible in the session");

    release.send(()).expect("release prepare barrier");
    finished.recv_timeout(Duration::from_secs(5)).expect("worker finished preparation");
    harness.step();
    let app = harness.state();
    assert_eq!(app.views.len(), 2, "one prepared document commits exactly once");
    assert_eq!(app.session.get(app.views[1].id).expect("new tab").info.pages.len(), 2);
    assert_eq!(app.active, Some(1));
    let _ = std::fs::remove_file(path);
}

struct ToolOpenFile(std::path::PathBuf);

impl Drop for ToolOpenFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[allow(clippy::expect_used)]
fn tool_open_file(case: &str, extension: &str, bytes: &[u8]) -> ToolOpenFile {
    let path = std::env::temp_dir().join(format!("pdfcraft-open-tool-{}-{case}.{extension}", std::process::id()));
    std::fs::write(&path, bytes).expect("write the synthetic tool input");
    ToolOpenFile(path)
}

fn tool_open_harness() -> Harness<'static, SamlutPdfApp> {
    let (mut harness, _) = harness();
    harness.state_mut().close_tab(0);
    harness.run_steps(2);
    harness
}

struct HeldToolOpen {
    started: std::sync::mpsc::Receiver<()>,
    release: std::sync::mpsc::Sender<()>,
    finished: std::sync::mpsc::Receiver<()>,
}

impl HeldToolOpen {
    fn install(harness: &mut Harness<'static, SamlutPdfApp>) -> Self {
        let (gate, started, release, finished) = open_worker::prepare_gate();
        harness.state_mut().open_prepare_gate = Some(gate);
        Self { started, release, finished }
    }

    #[allow(clippy::expect_used)]
    fn wait_started(&self) {
        self.started.recv_timeout(Duration::from_secs(5)).expect("the native open reached its preparation barrier");
    }

    fn complete(&self, harness: &mut Harness<'static, SamlutPdfApp>) {
        self.complete_within(harness, Duration::from_secs(5));
    }

    /// [`Self::complete`] for a preparation that may take up to `timeout`.
    #[allow(clippy::expect_used)]
    fn complete_within(&self, harness: &mut Harness<'static, SamlutPdfApp>, timeout: Duration) {
        self.release.send(()).expect("release the native preparation");
        self.finished.recv_timeout(timeout).expect("the native open returned its result");
        harness.run_steps(2);
    }
}

fn choose_export_tool(harness: &mut Harness<'static, SamlutPdfApp>, file: &ToolOpenFile) {
    harness.state_mut().pick_override = Some(vec![file.0.to_string_lossy().into_owned()]);
    harness.state_mut().run_command("export.text");
    harness.run_steps(2);
}

/// Picking a file for a tool must carry the tool through native preparation; another file
/// opened while it is pending must not become the tool's source.
#[allow(clippy::expect_used)]
fn chosen_tool_runs_after_preparation(extension: &str, bytes: Vec<u8>) {
    let mut harness = tool_open_harness();
    let held = HeldToolOpen::install(&mut harness);
    let file = tool_open_file("pending", extension, &bytes);
    choose_export_tool(&mut harness, &file);
    held.wait_started();
    assert!(harness.state().views.is_empty());
    assert!(harness.state().dialog.is_none(), "the tool cannot run before its document exists");
    harness.state_mut().open_bytes("other.pdf", None, fixture(3)).expect("another document opens while preparation is held");
    let other = harness.state().active_ids().expect("the other document is active").1;
    held.complete(&mut harness);
    let app = harness.state();
    let source = app.active_ids().expect("the chosen file becomes active").1;
    assert_ne!(source, other);
    assert_eq!(app.views.len(), 2, "the chosen file commits once and retains the other document");
    assert_eq!(app.session.get(other).expect("the other document is retained").info.pages.len(), 3);
    assert!(!app.session.get(other).expect("the other document is retained").dirty);
    let chosen = app.session.get(source).expect("the tool's source exists");
    if extension == "pdf" {
        assert_eq!(chosen.path.as_deref(), Some(file.0.to_string_lossy().as_ref()));
        assert_eq!(chosen.info.pages.len(), 2);
        assert_eq!(chosen.bytes.as_slice(), bytes.as_slice(), "the selected PDF's contents are retained");
    } else {
        assert!(chosen.dirty && chosen.path.is_none(), "conversion produces a new unsaved PDF");
        assert_eq!(chosen.info.pages.len(), 1);
        let mut renderer = pdfcraft_render::PageRenderer::new(chosen.bytes.clone(), Default::default());
        let output = renderer.render(pdfcraft_render::RenderRequest { page: 0, kind: pdfcraft_render::RequestKind::Text, ..Default::default() });
        let text = output.text.expect("read the converted text").plain_text();
        assert_eq!(text.split_whitespace().collect::<Vec<_>>().join(" "), std::str::from_utf8(&bytes).expect("synthetic input is UTF-8"));
    }
    assert!(matches!(app.dialog, Some(crate::Dialog::Export(_))), "the chosen Export tool runs after its source commits");
    assert!(app.pending_opens.is_empty());
}

#[test]
fn a_chosen_tool_runs_on_its_file_only_after_native_preparation_commits() {
    chosen_tool_runs_after_preparation("pdf", fixture(2));
}

#[test]
fn a_chosen_tool_runs_on_converted_text_only_after_native_preparation_commits() {
    chosen_tool_runs_after_preparation("txt", b"Synthetic text input for the selected export tool".to_vec());
}

#[allow(clippy::expect_used)]
fn encrypted_tool_fixture() -> Vec<u8> {
    let mut session = pdfcraft_engine::Session::new();
    let id = session.open("secret.pdf", None, Arc::new(fixture(2)), None).expect("open the synthetic PDF");
    session
        .apply(id, pdfcraft_engine::Edit::Protect(pdfcraft_engine::Protection { open_password: Some("tool-password".into()), ..Default::default() }))
        .expect("encrypt the synthetic PDF");
    session.save_bytes(id).expect("write the encrypted synthetic PDF").as_ref().clone()
}

#[test]
#[allow(clippy::expect_used)]
fn a_chosen_tool_survives_wrong_password_retry_and_runs_after_unlock() {
    let mut harness = tool_open_harness();
    let held = HeldToolOpen::install(&mut harness);
    let file = tool_open_file("encrypted-retry", "pdf", &encrypted_tool_fixture());
    choose_export_tool(&mut harness, &file);
    held.wait_started();
    held.complete(&mut harness);
    assert!(harness.state().password_prompt.is_some());
    assert!(harness.state().views.is_empty() && harness.state().dialog.is_none());

    harness.state_mut().submit_password(Some("wrong-password".into()));
    held.wait_started();
    assert!(harness.state().password_prompt.is_none(), "the submitted password is still being checked");
    held.complete(&mut harness);
    let prompt = harness.state().password_prompt.as_ref().expect("the wrong password is reported");
    assert!(prompt.error.is_some());
    assert_eq!(prompt.path.as_deref(), Some(file.0.to_string_lossy().as_ref()));
    assert!(harness.state().views.is_empty() && harness.state().dialog.is_none());

    harness.state_mut().submit_password(Some("tool-password".into()));
    held.wait_started();
    assert!(harness.state().dialog.is_none(), "the tool waits for authentication to succeed");
    held.complete(&mut harness);
    let app = harness.state();
    assert!(app.password_prompt.is_none() && app.pending_opens.is_empty());
    assert_eq!(app.views.len(), 1);
    let source = app.active_ids().expect("the unlocked document is active").1;
    assert_eq!(app.session.get(source).expect("the unlocked document exists").path.as_deref(), Some(file.0.to_string_lossy().as_ref()));
    assert!(matches!(app.dialog, Some(crate::Dialog::Export(_))), "the chosen tool survives the wrong-password retry");
}

#[test]
#[allow(clippy::expect_used)]
fn cancelling_a_chosen_tools_picker_or_password_never_runs_it_on_another_document() {
    let mut harness = tool_open_harness();
    harness.state_mut().pick_override = Some(Vec::new());
    harness.state_mut().run_command("export.text");
    harness.run_steps(2);
    assert!(harness.state().pending_opens.is_empty());
    assert!(harness.state().views.is_empty() && harness.state().dialog.is_none());

    let held = HeldToolOpen::install(&mut harness);
    let file = tool_open_file("encrypted-cancel", "pdf", &encrypted_tool_fixture());
    choose_export_tool(&mut harness, &file);
    held.wait_started();
    held.complete(&mut harness);
    assert!(harness.state().password_prompt.is_some());
    harness.state_mut().submit_password(None);
    harness.state_mut().open_bytes("other.pdf", None, fixture(3)).expect("a different document opens after cancellation");
    harness.run_steps(3);
    assert!(harness.state().password_prompt.is_none() && harness.state().pending_opens.is_empty());
    assert_eq!(harness.state().views.len(), 1);
    let id = harness.state().active_ids().expect("the other document is active").1;
    assert_eq!(harness.state().session.get(id).expect("the other document exists").name, "other.pdf");
    assert!(harness.state().dialog.is_none(), "cancelling discards the chosen tool's continuation");
}

#[test]
fn a_chosen_tool_does_not_run_when_native_preparation_rejects_the_file() {
    let mut harness = tool_open_harness();
    let held = HeldToolOpen::install(&mut harness);
    let file = tool_open_file("invalid", "pdf", b"%PDF-1.7\nnot a PDF object graph");
    choose_export_tool(&mut harness, &file);
    held.wait_started();
    held.complete(&mut harness);
    assert!(harness.state().views.is_empty() && harness.state().pending_opens.is_empty());
    assert!(harness.state().dialog.is_none() && harness.state().password_prompt.is_none());
    assert!(harness.state().toast.as_ref().is_some_and(|(message, _)| message.contains("Couldn't open")), "the open failure is reported");
}

#[test]
#[allow(clippy::expect_used)]
fn startup_intake_waits_for_local_authentication_and_keeps_its_own_background_password_prompt() {
    let (mut harness, _) = harness();
    let existing = harness.state().active_ids().expect("the existing document is active").1;
    let original = harness.state().session.get(existing).expect("the existing document is open").bytes.clone();
    let encrypted = encrypted_tool_fixture();
    harness.state_mut().open_bytes("local-secret.pdf", None, encrypted.clone()).expect("the local PDF asks for its password");
    let held = HeldToolOpen::install(&mut harness);
    harness.state_mut().submit_password(Some("tool-password".into()));
    held.wait_started();
    harness.state().startup_inbox.lock().expect("startup inbox").push(("startup-secret.pdf".into(), encrypted.clone()));
    harness.run_steps(2);
    assert_eq!(harness.state().startup_inbox.lock().expect("startup inbox").len(), 1, "startup bytes stay queued during local authentication");
    assert!(harness.state().password_prompt.is_none(), "no unrelated prompt is created during the held open");
    assert_eq!(harness.state().active_ids().map(|(_, id)| id), Some(existing));

    held.complete(&mut harness);
    let local = harness.state().active_ids().expect("the authenticated local document is active").1;
    assert_ne!(local, existing);
    assert_eq!(harness.state().session.get(local).expect("the local document is open").name, "local-secret.pdf");
    assert_eq!(harness.state().views.len(), 2);
    assert!(harness.state().startup_inbox.lock().expect("startup inbox").is_empty());
    let prompt = harness.state().password_prompt.as_ref().expect("the startup PDF retains its own password prompt after local completion");
    assert_eq!(prompt.name, "startup-secret.pdf");
    assert_eq!(prompt.bytes.as_slice(), encrypted.as_slice());
    assert!(!prompt.activate, "unlocking a late startup PDF must keep it in the background");

    harness.state_mut().submit_password(Some("tool-password".into()));
    held.wait_started();
    assert_eq!(harness.state().active_ids().map(|(_, id)| id), Some(local));
    held.complete(&mut harness);
    let app = harness.state();
    assert!(app.password_prompt.is_none() && app.pending_opens.is_empty());
    assert_eq!(app.views.len(), 3);
    assert_eq!(app.active_ids().map(|(_, id)| id), Some(local), "startup authentication does not steal the local document's focus");
    let startup = app.session.docs().iter().find(|doc| doc.name == "startup-secret.pdf").expect("the startup document is available");
    assert_ne!(startup.id, local);
    assert_eq!(startup.info.pages.len(), 2);
    assert_eq!(app.session.get(existing).expect("the existing document remains open").bytes, original);
}

#[test]
#[allow(clippy::expect_used)]
fn startup_intake_waits_through_wrong_password_retry_and_cancel_preserves_the_existing_document() {
    let (mut harness, _) = harness();
    let existing = harness.state().active_ids().expect("the existing document is active").1;
    let original = harness.state().session.get(existing).expect("the existing document is open").bytes.clone();
    harness.state_mut().open_bytes("local-secret.pdf", None, encrypted_tool_fixture()).expect("the local PDF asks for its password");
    let held = HeldToolOpen::install(&mut harness);
    harness.state_mut().submit_password(Some("wrong-password".into()));
    held.wait_started();
    harness.state().startup_inbox.lock().expect("startup inbox").push(("startup.pdf".into(), fixture(1)));
    harness.run_steps(2);
    assert_eq!(harness.state().startup_inbox.lock().expect("startup inbox").len(), 1, "startup bytes wait while the password is checked");
    assert_eq!(harness.state().active_ids().map(|(_, id)| id), Some(existing));

    held.complete(&mut harness);
    let prompt = harness.state().password_prompt.as_ref().expect("the local wrong-password prompt is retained");
    assert_eq!(prompt.name, "local-secret.pdf");
    assert!(prompt.error.is_some());
    assert_eq!(harness.state().startup_inbox.lock().expect("startup inbox").len(), 1, "startup bytes also wait for the user's retry or cancellation");
    assert_eq!(harness.state().views.len(), 1);
    harness.state_mut().submit_password(None);
    harness.run_steps(2);
    let app = harness.state();
    assert!(app.password_prompt.is_none() && app.pending_opens.is_empty());
    assert!(app.startup_inbox.lock().expect("startup inbox").is_empty());
    assert_eq!(app.views.len(), 2);
    assert_eq!(app.active_ids().map(|(_, id)| id), Some(existing), "cancelling the local open leaves the startup PDF in the background");
    assert!(!app.session.docs().iter().any(|doc| doc.name == "local-secret.pdf"));
    assert_eq!(app.session.docs().iter().find(|doc| doc.name == "startup.pdf").expect("the startup document is available").info.pages.len(), 1);
    assert_eq!(app.session.get(existing).expect("the existing document remains open").bytes, original);
}

#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
fn assert_tool_runs_after_background_open(extension: &str, bytes: Vec<u8>, pages: usize) {
    let (mut harness, _client) = harness();
    harness.state_mut().close_tab(0);
    let (gate, started, release, finished) = open_worker::prepare_gate();
    harness.state_mut().open_prepare_gate = Some(gate);
    let path = std::env::temp_dir().join(format!("pdfcraft-tool-worker-{}.{extension}", std::process::id()));
    std::fs::write(&path, &bytes).expect("write picked document");
    harness.state_mut().pick_override = Some(vec![path.to_string_lossy().into_owned()]);
    harness.state_mut().run_command("export.text");
    harness.step();
    started.recv_timeout(Duration::from_secs(5)).expect("the picked document reached preparation");
    assert!(harness.state().active.is_none());
    assert!(harness.state().dialog.is_none(), "the tool waits for its document");
    release.send(()).expect("release picked document preparation");
    finished.recv_timeout(Duration::from_secs(5)).expect("picked document prepared");
    harness.step();
    let app = harness.state();
    assert_eq!(app.views.len(), 1, "the chosen document opens once");
    assert_eq!(app.session.get(app.views[0].id).expect("chosen document").info.pages.len(), pages);
    assert!(matches!(app.dialog, Some(crate::Dialog::Export(_))), "the chosen tool runs after preparation: {:?}", app.dialog);
    harness.run_steps(2);
    assert_eq!(harness.state().views.len(), 1);
    assert_eq!(std::fs::read(&path).expect("read unchanged input"), bytes);
    let _ = std::fs::remove_file(path);
}

#[test]
fn tool_from_home_runs_after_pdf_preparation() {
    assert_tool_runs_after_background_open("pdf", fixture(2), 2);
}

#[test]
fn tool_from_home_runs_after_text_conversion() {
    assert_tool_runs_after_background_open("txt", b"Synthetic document for a chosen tool".to_vec(), 1);
}

#[test]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
fn a_startup_document_waits_for_an_active_document_to_prepare() {
    let (mut harness, _client) = harness();
    harness.state_mut().close_tab(0);
    let (gate, started, release, finished) = open_worker::prepare_gate();
    harness.state_mut().open_prepare_gate = Some(gate);
    let path = std::env::temp_dir().join(format!("pdfcraft-startup-worker-{}.pdf", std::process::id()));
    std::fs::write(&path, fixture(2)).expect("write chosen document");
    harness.state_mut().open_path(&path.to_string_lossy());
    started.recv_timeout(Duration::from_secs(5)).expect("chosen document reached preparation");
    harness.state().startup_inbox.lock().expect("startup inbox").push(("startup.pdf".into(), fixture(1)));
    harness.step();
    assert_eq!(harness.state().startup_inbox.lock().expect("startup inbox").len(), 1, "startup bytes wait for the pending active open");
    assert!(harness.state().views.is_empty());
    release.send(()).expect("release chosen document preparation");
    finished.recv_timeout(Duration::from_secs(5)).expect("chosen document prepared");
    harness.step();
    assert_eq!(harness.state().views.len(), 2);
    assert_eq!(harness.state().active, Some(0), "the chosen document keeps focus");
    let _ = std::fs::remove_file(path);
}

#[test]
#[allow(clippy::expect_used)]
fn tool_modal_keeps_picked_recipient_when_other_open_is_ready() {
    for same_batch in [true, false] {
        let timing = if same_batch { "batch" } else { "later" };
        let original_a = fixture(2);
        let original_b = fixture(1);
        let picked = tool_open_file(&format!("recipient-{timing}-a"), "pdf", &original_a);
        let other = tool_open_file(&format!("recipient-{timing}-b"), "pdf", &original_b);
        let mut harness = tool_open_harness();
        harness.state_mut().pick_override = Some(vec![picked.0.to_string_lossy().into_owned()]);
        let held = HeldToolOpen::install(&mut harness);
        harness.state_mut().run_command("export.text");
        harness.step();
        held.started.recv_timeout(Duration::from_secs(5)).expect("picked A reached prepare barrier");
        harness.state_mut().open_path(other.0.to_string_lossy().as_ref());
        held.release.send(()).expect("release picked A");
        held.finished.recv_timeout(Duration::from_secs(5)).expect("picked A is ready");
        held.started.recv_timeout(Duration::from_secs(5)).expect("ordinary B reached prepare barrier");
        if same_batch {
            held.release.send(()).expect("release ordinary B before A admission");
            held.finished.recv_timeout(Duration::from_secs(5)).expect("ordinary B is also ready");
        }
        harness.step();
        assert!(matches!(harness.state().dialog, Some(crate::Dialog::Export(_))));
        let active = harness.state().active.expect("active Export recipient");
        let doc = harness.state().session.get(harness.state().views[active].id).expect("Export recipient document");
        assert_eq!(doc.path.as_deref(), Some(picked.0.to_string_lossy().as_ref()), "Export must retain picked A in {timing} completion timing");
        assert_eq!(doc.info.pages.len(), 2);
        assert!(!doc.dirty && doc.can_undo().is_none() && doc.can_redo().is_none());
        assert_eq!(doc.saved_bytes().as_slice(), original_a.as_slice());
        assert_eq!(harness.state().views.len(), 1);
        assert_eq!(harness.state().pending_opens.len(), 1);
        if !same_batch {
            held.release.send(()).expect("release ordinary B after A Export opens");
            held.finished.recv_timeout(Duration::from_secs(5)).expect("ordinary B is now ready");
        }
        harness.run_steps(2);
        assert!(matches!(harness.state().dialog, Some(crate::Dialog::Export(_))));
        assert_eq!(harness.state().active, Some(active));
        assert_eq!(harness.state().views.len(), 1, "ready B stays unadmitted while A's modal is open");
        assert_eq!(harness.state().pending_opens.len(), 1);
        assert_eq!(harness.state().pending_opens[0].path.as_deref(), Some(other.0.to_string_lossy().as_ref()));
        // Use the actual modal's Cancel button, rather than clearing its state directly.
        harness.get_by_label("Cancel").click();
        harness.run_steps(2);
        assert!(harness.state().dialog.is_none() && harness.state().pending_opens.is_empty());
        assert_eq!(harness.state().views.len(), 2, "cancel releases B's retained result exactly once");
        let active = harness.state().active.expect("ordinary B activates after cancel");
        let doc = harness.state().session.get(harness.state().views[active].id).expect("ordinary B document");
        assert_eq!(doc.path.as_deref(), Some(other.0.to_string_lossy().as_ref()));
        assert_eq!(doc.info.pages.len(), 1);
        assert!(!doc.dirty && doc.can_undo().is_none() && doc.can_redo().is_none());
        assert_eq!(doc.saved_bytes().as_slice(), original_b.as_slice());
        harness.run_steps(2);
        assert_eq!(harness.state().views.len(), 2);
        assert!(harness.state().dialog.is_none(), "A's tool does not run again after B admission");
        for (file, original) in [(&picked, &original_a), (&other, &original_b)] {
            assert_eq!(std::fs::read(&file.0).expect("read unchanged modal fixture"), *original);
        }
    }
}

#[test]
#[allow(clippy::expect_used)]
fn tool_password_prompt_retains_other_ready_open_through_retry() {
    let protected = encrypted_tool_fixture();
    let picked = tool_open_file("password-recipient-a", "pdf", &protected);
    let other = tool_open_file("password-recipient-b", "pdf", &fixture(2));
    let mut harness = tool_open_harness();
    harness.state_mut().pick_override = Some(vec![picked.0.to_string_lossy().into_owned()]);
    let held = HeldToolOpen::install(&mut harness);
    harness.state_mut().run_command("export.text");
    harness.step();
    held.started.recv_timeout(Duration::from_secs(5)).expect("encrypted A reached prepare barrier");
    harness.state_mut().open_path(other.0.to_string_lossy().as_ref());
    held.release.send(()).expect("release encrypted A");
    held.finished.recv_timeout(Duration::from_secs(5)).expect("encrypted A is ready");
    held.started.recv_timeout(Duration::from_secs(5)).expect("ordinary B reached prepare barrier");
    held.release.send(()).expect("release ordinary B");
    held.finished.recv_timeout(Duration::from_secs(5)).expect("ordinary B is ready before prompt admission");
    harness.step();
    let prompt = harness.state().password_prompt.as_ref().expect("picked A password prompt");
    assert_eq!(prompt.path.as_deref(), Some(picked.0.to_string_lossy().as_ref()));
    assert_eq!(prompt.then, Some("export.text"));
    harness.run_steps(2);
    assert!(harness.state().views.is_empty());
    assert_eq!(harness.state().pending_opens.len(), 1, "B cannot replace A's visible password prompt");
    harness.state_mut().submit_password(Some("wrong-password".into()));
    held.wait_started();
    held.complete(&mut harness);
    // During the retry gap no modal exists, so ordinary B may admit. A still owns its
    // continuation and its wrong-password prompt, and success must reactivate A.
    assert_eq!(harness.state().views.len(), 1);
    let prompt = harness.state().password_prompt.as_ref().expect("picked A wrong-password prompt");
    assert_eq!(prompt.path.as_deref(), Some(picked.0.to_string_lossy().as_ref()));
    assert!(prompt.error.is_some());
    assert_eq!(prompt.then, Some("export.text"));
    assert!(harness.state().dialog.is_none());
    harness.state_mut().submit_password(Some("tool-password".into()));
    held.wait_started();
    held.complete(&mut harness);
    assert!(harness.state().password_prompt.is_none() && harness.state().pending_opens.is_empty());
    assert_eq!(harness.state().views.len(), 2);
    assert!(matches!(harness.state().dialog, Some(crate::Dialog::Export(_))));
    let active = harness.state().active.expect("A reactivates for Export");
    let doc = harness.state().session.get(harness.state().views[active].id).expect("A Export recipient");
    assert_eq!(doc.path.as_deref(), Some(picked.0.to_string_lossy().as_ref()));
    assert_eq!(doc.info.pages.len(), 2);
    assert!(!doc.dirty && doc.can_undo().is_none());
    harness.run_steps(2);
    assert_eq!(harness.state().active, Some(active));
    harness.get_by_label("Cancel").click();
    harness.run_steps(2);
    assert!(harness.state().dialog.is_none() && harness.state().pending_opens.is_empty());
    assert_eq!(harness.state().views.len(), 2);
    assert_eq!(std::fs::read(&picked.0).expect("read original encrypted A"), protected.as_slice());
}

#[test]
#[allow(clippy::expect_used)]
fn tool_picker_keeps_picked_recipient_when_other_open_is_ready() {
    for cancel in [false, true] {
        let case = if cancel { "picker-cancel" } else { "picker-insert" };
        let original_a = fixture(2);
        let original_b = fixture(1);
        let original_c = fixture(1);
        let picked = tool_open_file(&format!("{case}-a"), "pdf", &original_a);
        let other = tool_open_file(&format!("{case}-b"), "pdf", &original_b);
        let insert = tool_open_file(&format!("{case}-c"), "pdf", &original_c);
        let mut harness = tool_open_harness();
        harness.state_mut().pick_override = Some(vec![picked.0.to_string_lossy().into_owned()]);
        let held = HeldToolOpen::install(&mut harness);
        harness.state_mut().run_command("page.insert");
        harness.step();
        held.started.recv_timeout(Duration::from_secs(5)).expect("picked A reached prepare barrier");
        assert!(harness.state().views.is_empty());
        assert_eq!(harness.state().pending_opens.len(), 1);
        harness.state_mut().open_path(other.0.to_string_lossy().as_ref());
        // A's first picker was consumed above. Its real Insert pages continuation must
        // now queue this second picker, bound to A, when the prepared document commits.
        harness.state_mut().pick_override = Some(if cancel { Vec::new() } else { vec![insert.0.to_string_lossy().into_owned()] });
        held.release.send(()).expect("release picked A");
        held.finished.recv_timeout(Duration::from_secs(5)).expect("picked A reply is ready");
        held.started.recv_timeout(Duration::from_secs(5)).expect("ordinary B reached prepare barrier");
        held.release.send(()).expect("release ordinary B");
        held.finished.recv_timeout(Duration::from_secs(5)).expect("ordinary B reply is also ready");
        assert_eq!(harness.state().pending_opens.len(), 2);
        let files = PickerFiles {
            picked: &picked,
            other: &other,
            insert: &insert,
            original_a: &original_a,
            original_b: &original_b,
            original_c: &original_c,
        };
        let a_id = assert_picker_keeps_a_visible(&mut harness, &files);
        assert_picker_completion_releases_b(&mut harness, a_id, cancel, &files);
    }
}

struct PickerFiles<'a> {
    picked: &'a ToolOpenFile,
    other: &'a ToolOpenFile,
    insert: &'a ToolOpenFile,
    original_a: &'a [u8],
    original_b: &'a [u8],
    original_c: &'a [u8],
}

fn assert_picker_keeps_a_visible(harness: &mut Harness<'static, SamlutPdfApp>, files: &PickerFiles<'_>) -> pdfcraft_engine::DocId {
    // Poll admission separately from consuming the picker callback: this reproduces
    // the same ordering as a UI frame, with both worker replies already available.
    harness.state_mut().poll_pending_opens();
    assert_eq!(harness.state().views.len(), 1, "ready B must wait for A's Insert pages picker");
    assert_eq!(harness.state().active, Some(0));
    assert!(harness.state().dialog.is_none() && harness.state().password_prompt.is_none());
    let a_id = harness.state().views[0].id;
    let doc = harness.state().session.get(a_id);
    assert!(doc.is_some(), "picked A before picker completion");
    if let Some(doc) = doc {
        assert_eq!(doc.path.as_deref(), Some(files.picked.0.to_string_lossy().as_ref()));
        assert_eq!(doc.info.pages.len(), 2);
        assert!(!doc.dirty && doc.can_undo().is_none() && doc.can_redo().is_none());
    }
    assert_eq!(harness.state().pending_opens.len(), 1);
    assert_eq!(harness.state().pending_opens[0].path.as_deref(), Some(files.other.0.to_string_lossy().as_ref()));
    harness.state_mut().poll_pending_opens();
    assert_eq!(harness.state().views.len(), 1, "B remains held until the queued picker result is consumed");
    assert_eq!(harness.state().active, Some(0));
    a_id
}

fn assert_picker_completion_releases_b(
    harness: &mut Harness<'static, SamlutPdfApp>,
    a_id: pdfcraft_engine::DocId,
    cancel: bool,
    files: &PickerFiles<'_>,
) {
    // Consume the actual native-picker callback (or its empty-path cancellation).
    harness.state_mut().process_picked();
    assert_document_a_after_picker(harness, a_id, cancel);
    assert_eq!(harness.state().views.len(), 1);
    assert_eq!(harness.state().pending_opens.len(), 1);
    assert_eq!(harness.state().active, Some(0));

    harness.step();
    assert!(harness.state().pending_opens.is_empty());
    assert_eq!(harness.state().views.len(), 2, "picker completion releases B exactly once");
    let active = harness.state().active;
    assert!(active.is_some(), "B activates after picker completion");
    if let Some(active) = active {
        assert_document_b_after_picker(harness, active, files);
    }
    harness.run_steps(2);
    assert!(harness.state().pending_opens.is_empty() && harness.state().dialog.is_none());
    assert_eq!(harness.state().views.len(), 2);
    assert_eq!(harness.state().active, active);
    assert_document_a_after_picker(harness, a_id, cancel);
    assert_a_saved_source(harness, a_id, files.original_a);
    assert_picker_files_unchanged(files);
}

fn assert_document_a_after_picker(harness: &Harness<'static, SamlutPdfApp>, a_id: pdfcraft_engine::DocId, cancel: bool) {
    let expected_pages = if cancel { 2 } else { 3 };
    let doc = harness.state().session.get(a_id);
    assert!(doc.is_some(), "A after picker completion");
    if let Some(doc) = doc {
        assert_eq!(doc.info.pages.len(), expected_pages);
        assert_eq!(doc.dirty, !cancel);
        assert_eq!(doc.can_undo().is_some(), !cancel);
        assert!(doc.can_redo().is_none());
    }
}

fn assert_document_b_after_picker(harness: &Harness<'static, SamlutPdfApp>, active: usize, files: &PickerFiles<'_>) {
    let doc = harness.state().session.get(harness.state().views[active].id);
    assert!(doc.is_some(), "ordinary B document");
    if let Some(doc) = doc {
        assert_eq!(doc.path.as_deref(), Some(files.other.0.to_string_lossy().as_ref()));
        assert_eq!(doc.info.pages.len(), 1);
        assert!(!doc.dirty && doc.can_undo().is_none() && doc.can_redo().is_none());
    }
}

fn assert_a_saved_source(harness: &Harness<'static, SamlutPdfApp>, a_id: pdfcraft_engine::DocId, original: &[u8]) {
    let doc = harness.state().session.get(a_id);
    assert!(doc.is_some(), "A retains exactly one insertion or cancellation");
    if let Some(doc) = doc {
        assert_eq!(doc.saved_bytes().as_slice(), original, "insertion preserves A's saved source");
    }
}

fn assert_picker_files_unchanged(files: &PickerFiles<'_>) {
    for (file, original) in [(files.picked, files.original_a), (files.other, files.original_b), (files.insert, files.original_c)] {
        let bytes = std::fs::read(&file.0);
        assert!(bytes.is_ok(), "read unchanged original picker fixture: {bytes:?}");
        if let Ok(bytes) = bytes {
            assert_eq!(bytes, original);
        }
    }
}

#[test]
#[allow(clippy::expect_used, clippy::unwrap_used)]
fn inline_tool_open_keeps_its_command_for_pdf_conversion_and_password_retry() {
    for (name, bytes, encrypted) in
        [("plain.pdf", fixture(1), false), ("converted.txt", b"Text to export".to_vec(), false), ("locked.pdf", encrypted_tool_fixture(), true)]
    {
        let path = std::env::temp_dir().join(format!("pdfcraft-inline-tool-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).expect("write selected file");
        let mut app = SamlutPdfApp::new();
        app.set_option("language", "en").expect("language preference");
        assert!(app.ctx.is_none(), "this exercises the no-context inline path");
        app.open_path_then(&path.to_string_lossy(), Some("export.text"));
        if encrypted {
            assert!(app.dialog.is_none());
            assert_eq!(app.password_prompt.as_ref().expect("password prompt").then, Some("export.text"));
            app.submit_password(Some("wrong".into()));
            assert!(app.password_prompt.as_ref().expect("wrong-password prompt").error.is_some());
            assert!(app.dialog.is_none());
            app.submit_password(Some("tool-password".into()));
        }
        assert_eq!(app.views.len(), 1);
        assert_eq!(app.active, Some(0));
        assert!(matches!(app.dialog, Some(crate::Dialog::Export(_))), "the inline {name} retains its export command");
        let _ = std::fs::remove_file(path);
    }
}

#[test]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
fn startup_files_wait_for_absolute_link_consent_and_preparation() {
    let (mut h, _) = harness();
    let source = h.state().views[0].id;
    let path = std::env::temp_dir().join(format!("pdfcraft-open-consented-startup-{}.pdf", std::process::id()));
    std::fs::write(&path, fixture(2)).expect("write linked PDF");
    h.state_mut().open_remote_link(source, path.to_string_lossy().into_owned(), pdfcraft_render::RemoteDestination::Default);
    h.state().startup_inbox.lock().expect("startup queue").push(("startup.pdf".into(), fixture(1)));
    h.step();
    assert!(h.state().pending_remote_link.is_some());
    assert_eq!(h.state().startup_inbox.lock().expect("startup queue").len(), 1);
    assert_eq!(h.state().views.len(), 1, "startup cannot replace the consent interaction");

    let (gate, started, release, finished) = open_worker::prepare_gate();
    h.state_mut().open_prepare_gate = Some(gate);
    h.state_mut().resolve_pending_remote_link(true);
    started.recv_timeout(Duration::from_secs(5)).expect("worker reached prepare barrier");
    h.step();
    let queued = h.state().startup_inbox.lock().expect("startup queue").len();
    let visible = h.state().views.len();
    // Always release before asserting: a failure must not strand the worker at the barrier.
    release.send(()).expect("release prepare barrier");
    finished.recv_timeout(Duration::from_secs(5)).expect("worker finished preparation");
    assert_eq!(queued, 1, "startup bytes wait while the approved linked PDF prepares");
    assert_eq!(visible, 1);
    h.step();
    let app = h.state();
    assert_eq!(app.views.len(), 3);
    assert_eq!(app.session.get(app.views[1].id).expect("linked document").path.as_deref(), path.to_str());
    assert_eq!(app.session.get(app.views[2].id).expect("startup document").name, "startup.pdf");
    assert_eq!(app.active, Some(1), "the user's approved navigation keeps focus");
    let _ = std::fs::remove_file(path);
}

#[test]
fn launch_layout_waits_for_cli_opens_and_preserves_restored_tabs() {
    use crate::canvas::PageLayout;
    // Controlled worker replies exercise both completion orders without scheduling races.
    for reverse in [false, true] {
        for count in [1, 2] {
            for restored in [false, true] {
                let mut app = SamlutPdfApp::new();
                app.set_option("default-layout", "continuous").unwrap();
                if restored {
                    app.open_bytes("restored.pdf", None, fixture(1)).unwrap();
                }
                let offset = usize::from(restored);
                let mut replies = Vec::new();
                for token in 0..count {
                    let name = format!("cli-{token}.pdf");
                    let bytes = Arc::new(fixture(2));
                    let prepared = app.session.prepare_open(&name, None, bytes.clone(), None);
                    let (sender, receiver) = std::sync::mpsc::channel();
                    app.pending_opens.push(crate::PendingOpen {
                        token,
                        receiver,
                        name,
                        path: None,
                        stamp: None,
                        activate: true,
                        after_open: None,
                        recovered: None,
                        then: None,
                        display_override: Some((PageLayout::TwoUp, false)),
                        ready: None,
                    });
                    replies.push((
                        sender,
                        open_worker::ResultMessage { token, kind: open_worker::ResultKind::Prepared { bytes, result: Box::new(prepared) } },
                    ));
                }
                app.set_launch_layout("single").unwrap();
                if restored {
                    assert!(app.views[0].continuous(), "pending --layout must not target the restored tab");
                }
                if reverse {
                    replies.reverse();
                }
                for (index, (sender, reply)) in replies.into_iter().enumerate() {
                    let name = format!("cli-{}.pdf", reply.token);
                    sender.send(reply).unwrap();
                    app.poll_pending_opens();
                    let view = &app.views[index + offset];
                    assert_eq!(view.layout, if index + 1 == count as usize { PageLayout::Single } else { PageLayout::TwoUp });
                    assert!(!view.continuous());
                    assert_eq!(app.session.get(view.id).unwrap().name, name);
                }
                assert_eq!(app.active, Some(count as usize + offset - 1));
                if restored {
                    assert_eq!(app.views[0].layout, PageLayout::Single);
                    assert!(app.views[0].continuous());
                }
                assert_eq!(app.view_defaults.layout, PageLayout::Single);
                assert!(app.view_defaults.continuous);
                assert_eq!(serde_json::from_str::<Value>(&app.persist()).unwrap()["default_layout"], "continuous");
                // Ordinary later opens cannot inherit either launch override.
                app.open_bytes("later.pdf", None, fixture(1)).unwrap();
                assert!(app.views.last().unwrap().continuous());
            }
        }
    }
}

#[test]
fn launch_layout_failed_or_cancelled_opens_do_not_target_existing_documents() {
    use crate::canvas::PageLayout;
    for cancel in [false, true] {
        let mut app = SamlutPdfApp::new();
        app.set_option("default-layout", "continuous").unwrap();
        app.open_bytes("restored.pdf", None, fixture(1)).unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        app.pending_opens.push(crate::PendingOpen {
            token: 0,
            receiver,
            name: "cli.pdf".into(),
            path: None,
            stamp: None,
            activate: true,
            after_open: None,
            recovered: None,
            then: None,
            display_override: Some((PageLayout::TwoUp, false)),
            ready: None,
        });
        app.set_launch_layout("single").unwrap();
        assert!(app.set_launch_layout("invalid").is_err());
        let kind = if cancel {
            open_worker::ResultKind::Prepared { bytes: Arc::new(fixture(1)), result: Box::new(Err(pdfcraft_render::OpenError::NeedsPassword)) }
        } else {
            open_worker::ResultKind::ReadFailed("synthetic read failure".into())
        };
        sender.send(open_worker::ResultMessage { token: 0, kind }).unwrap();
        app.poll_pending_opens();
        if cancel {
            app.submit_password(None);
        }
        assert!(app.launch_layout.is_none());
        assert_eq!(app.views.len(), 1);
        assert!(app.views[0].continuous());
        app.open_bytes("later.pdf", None, fixture(1)).unwrap();
        assert!(app.views[1].continuous());
    }
}

#[test]
fn flagged_startup_opens_wait_for_password_ownership_before_the_first_frame() {
    use crate::canvas::PageLayout;
    let locked = tool_open_file("launch-locked", "pdf", &encrypted_tool_fixture());
    let second = tool_open_file("launch-second", "pdf", &fixture(2));
    let mut app = SamlutPdfApp::new();
    app.set_option("default-layout", "continuous").unwrap();
    app.open_path_with_display(locked.0.to_str().unwrap(), PageLayout::TwoUp, false);
    let bytes = app.password_prompt.as_ref().unwrap().bytes.clone();
    app.open_path_with_display(locked.0.to_str().unwrap(), PageLayout::TwoUp, false);
    assert!(app.pending_opens.is_empty(), "repeating the locked file keeps its original prompt");
    app.open_path_with_display(second.0.to_str().unwrap(), PageLayout::TwoUp, false);
    assert_eq!(app.pending_opens.len(), 1);
    assert!(Arc::ptr_eq(&app.password_prompt.as_ref().unwrap().bytes, &bytes));
    app.set_launch_layout("single").unwrap();
    app.submit_password(Some("wrong".into()));
    assert!(app.password_prompt.as_ref().unwrap().error.is_some());
    app.submit_password(Some("tool-password".into()));
    assert_eq!(app.views.len(), 1);
    assert_eq!(app.views[0].layout, PageLayout::TwoUp);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !app.pending_opens.is_empty() {
        assert!(std::time::Instant::now() < deadline);
        app.poll_pending_opens();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(app.views.len(), 2);
    assert_eq!(app.views[1].layout, PageLayout::Single);
    assert!(!app.views[1].continuous());
    assert!(app.view_defaults.continuous);
}

/// #1928: a new file handed over by the OS (Finder, or another launch) raises the window at once,
/// before it is prepared, and is the selected tab once it opens.
#[test]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
fn a_new_file_from_the_os_brings_the_window_forward_before_it_is_prepared() {
    let (mut harness, _client) = harness();
    let (gate, started, release, finished) = open_worker::prepare_gate();
    harness.state_mut().open_prepare_gate = Some(gate);
    let path = std::env::temp_dir().join(format!("pdfcraft-os-open-worker-{}.pdf", std::process::id()));
    std::fs::write(&path, fixture(2)).expect("write the handed-over PDF");
    let mut queue = vec![crate::OsEvent::Open(vec![path.to_string_lossy().into_owned()])];
    harness.state_mut().os_events = Some(Box::new(move || std::mem::take(&mut queue)));
    harness.step();
    started.recv_timeout(Duration::from_secs(5)).expect("the handed-over PDF reached preparation");
    let commands: Vec<_> = harness.output().viewport_output.values().flat_map(|v| v.commands.clone()).collect();
    let visible = harness.state().views.len();
    // Always release before asserting: a failure must not strand the worker at the barrier.
    release.send(()).expect("release the handed-over PDF");
    finished.recv_timeout(Duration::from_secs(5)).expect("the handed-over PDF prepared");
    assert!(commands.contains(&egui::ViewportCommand::Minimized(false)), "{commands:?}");
    assert!(commands.contains(&egui::ViewportCommand::Focus), "{commands:?}");
    assert_eq!(visible, 1, "the window comes forward while the file is still preparing");
    harness.step();
    let app = harness.state();
    assert_eq!(app.views.len(), 2);
    let active = app.active.expect("a selected document");
    let doc = app.session.get(app.views[active].id).expect("the handed-over document");
    assert_eq!(doc.path.as_deref(), Some(path.to_string_lossy().as_ref()), "the new file is the selected tab");
    assert_eq!(doc.info.pages.len(), 2);
    let _ = std::fs::remove_file(path);
}

/// A file waiting for room in the open queue, named again with a tool (Open and run), keeps
/// that tool; a later repeat without one doesn't drop it.
#[test]
fn a_repeated_waiting_open_keeps_the_tool_it_brings() {
    let file = tool_open_file("deferred-tool", "pdf", &fixture(1));
    let path = file.0.to_string_lossy().into_owned();
    let mut app = SamlutPdfApp::new();
    app.deferred_opens.push_back(crate::DeferredOpen { path: path.clone(), after_open: None, then: None, display_override: None });
    assert_eq!(app.open_path_then(&path, Some("export.text")), crate::OpenOutcome::Pending);
    assert_eq!(app.deferred_opens.len(), 1);
    assert_eq!(app.deferred_opens.front().and_then(|d| d.then), Some("export.text"));
    assert_eq!(app.open_path(&path), crate::OpenOutcome::Pending);
    assert_eq!(app.deferred_opens.front().and_then(|d| d.then), Some("export.text"));
}

/// A password retry submits with priority and succeeds even when the open worker queue is full
/// of ordinary background documents, placing the retry at the head of the worker queue.
#[test]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
fn password_retry_submits_with_priority_when_worker_queue_is_full() {
    let (gate, started, release, finished) = open_worker::prepare_gate();
    let worker = open_worker::OpenWorker::new(Some(gate)).expect("worker");
    let pdf = Arc::new(fixture(1));
    let open_context = pdfcraft_engine::Session::new().open_context();

    // Fill the worker queue to its limit while the gate holds the worker on the first job.
    let _first =
        worker.submit(1, open_context.clone(), "first.pdf".into(), None, None, open_worker::Input::Bytes(pdf.clone())).expect("submit first");
    started.recv_timeout(Duration::from_secs(5)).expect("first job reached gate");

    for token in 2..=(open_worker::MAX_QUEUED_OPENS as u64 + 1) {
        worker
            .submit(token, open_context.clone(), format!("doc-{token}.pdf"), None, None, open_worker::Input::Bytes(pdf.clone()))
            .expect("queue up to limit");
    }

    // At capacity, an ordinary submit fails with the capacity error.
    let overflow = worker.submit(999, open_context.clone(), "overflow.pdf".into(), None, None, open_worker::Input::Bytes(pdf.clone()));
    assert_eq!(overflow.err(), Some("too many documents are waiting to open".into()));

    // A priority submit (such as a password prompt retry) succeeds and enters the queue.
    let priority_token = 1000;
    let priority_recv = worker.submit_priority(
        priority_token,
        open_context.clone(),
        "password-retry.pdf".into(),
        None,
        Some(zeroize::Zeroizing::new("secret".into())),
        open_worker::Input::Bytes(pdf.clone()),
    );
    assert!(priority_recv.is_ok(), "priority submit must bypass the queued opens limit");

    // Release the first job; the priority job must be processed next because it was pushed to the front.
    release.send(()).expect("release first");
    finished.recv_timeout(Duration::from_secs(5)).expect("first finished");

    started.recv_timeout(Duration::from_secs(5)).expect("priority job reached gate next");
    release.send(()).expect("release priority");
    finished.recv_timeout(Duration::from_secs(5)).expect("priority finished");

    let priority_result = priority_recv.unwrap().recv_timeout(Duration::from_secs(5)).expect("priority result");
    assert_eq!(priority_result.token, priority_token);
}

/// A password prompt keeps a place in the worker's bounded queue for its retry: files named after
/// the protected one fill the rest and wait in order, and the retry is queued, not refused as
/// "too many documents are waiting to open" while the worker has yet to take the others.
#[test]
#[allow(clippy::expect_used)]
fn a_password_prompt_keeps_a_place_in_the_open_queue_for_its_retry() {
    let mut harness = tool_open_harness();
    let held = HeldToolOpen::install(&mut harness);
    let locked = tool_open_file("queue-locked", "pdf", &encrypted_tool_fixture());
    harness.state_mut().open_path(&locked.0.to_string_lossy());
    held.wait_started();
    let others: Vec<ToolOpenFile> =
        (0..open_worker::MAX_QUEUED_OPENS + 4).map(|i| tool_open_file(&format!("queue-{i}"), "pdf", &fixture(1))).collect();
    for file in &others {
        harness.state_mut().open_path(&file.0.to_string_lossy());
    }
    held.complete(&mut harness);
    let app = harness.state();
    assert!(app.password_prompt.is_some(), "the protected file asks for its password");
    assert!(app.pending_opens.len() < open_worker::MAX_QUEUED_OPENS, "one place stays free: {} waiting", app.pending_opens.len());
    assert!(!app.deferred_opens.is_empty(), "the rest wait their turn");
    harness.state_mut().submit_password(Some("tool-password".into()));
    let app = harness.state();
    assert!(app.password_prompt.is_none(), "the retry is queued: {:?}", app.password_prompt.as_ref().and_then(|p| p.error.clone()));
    assert!(app.password_retry.is_some());
}

/// A Word document built from the synthetic fixture (Samlut PDF's own Word export).
#[allow(clippy::expect_used)]
fn synthetic_docx() -> Vec<u8> {
    let mut session = pdfcraft_engine::Session::new();
    let id = session.open("source.pdf", None, Arc::new(fixture(1)), None).expect("open the fixture");
    session.get(id).expect("the fixture").export_office(pdfcraft_engine::compare::OfficeFormat::Docx)
}

/// File ▸ Open of a Word document: LibreOffice runs on the open worker, never on the frame
/// thread, and the result opens as a new, unsaved PDF. Without LibreOffice the user is
/// told it is needed, rather than that the file is a broken PDF.
#[test]
#[allow(clippy::expect_used)]
fn file_open_converts_an_office_document_on_the_worker() {
    let mut harness = tool_open_harness();
    let held = HeldToolOpen::install(&mut harness);
    let file = tool_open_file("office", "docx", &synthetic_docx());
    harness.state_mut().pick_override = Some(vec![file.0.to_string_lossy().into_owned()]);
    harness.state_mut().run_command("file.open");
    harness.run_steps(2);
    held.wait_started();
    assert!(harness.state().views.is_empty(), "nothing opens before the conversion finishes");
    // An installed LibreOffice takes seconds; it is stopped after 120 s.
    held.complete_within(&mut harness, Duration::from_secs(150));
    let app = harness.state();
    assert!(app.pending_opens.is_empty());
    if let Some(view) = app.views.first() {
        let doc = app.session.get(view.id).expect("the converted document");
        // Named after the Word file: `<stem>.docx` opens as `<stem>.pdf`.
        assert_eq!(doc.name, format!("pdfcraft-open-tool-{}-office.pdf", std::process::id()));
        assert!(doc.path.is_none(), "the converted PDF is new and unsaved, not the .docx on disk");
    } else {
        let message = app.toast.as_ref().map(|(message, _)| message.clone()).unwrap_or_default();
        assert!(message.contains("LibreOffice, which isn't installed"), "the failure names the missing dependency: {message}");
    }
}

#[test]
fn the_open_picker_defaults_to_pdf_and_offers_images_office_text_and_all_files() {
    let filters = SamlutPdfApp::open_filters();
    let names: Vec<&str> = filters.iter().map(|(name, _)| name.as_str()).collect();
    #[cfg(not(target_os = "macos"))]
    assert_eq!(names, ["PDF", "Images", "Office documents", "Text", "All files"]);
    #[cfg(target_os = "macos")]
    assert_eq!(names, ["PDF", "Images", "Office documents", "Text"]);
    let extensions = |name: &str| filters.iter().find(|(n, _)| n == name).map(|(_, e)| e.clone()).unwrap_or_default();
    assert_eq!(extensions("PDF"), ["pdf"]);
    assert_eq!(extensions("Images"), pdfcraft_engine::IMAGE_EXTENSIONS);
    assert!(["doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "rtf"].iter().all(|e| extensions("Office documents").contains(e)));
    assert_eq!(extensions("Text"), pdfcraft_engine::TEXT_EXTENSIONS);
}

/// The merge choice travels with the request, not in a flag on the app: a cancelled merge cannot make
/// the *next* ordinary insert merge. The undo label names which edit was applied.
///
/// **Limit, stated:** this proves the *mode* and the undo label on plain fixtures. It does not read the
/// saved bookmark content — the automation-side test (`merging_an_inserted_pdf_combines_…`) does that,
/// and the coordinator's own saved-PDF workflow checks the visible result.
#[test]
fn a_merging_insert_does_not_leak_into_the_next_one() {
    let a = fixture(2);
    let mut harness = tool_open_harness();
    let doc = tool_open_file("merge-doc", "pdf", &a);
    harness.state_mut().open_path(doc.0.to_string_lossy().as_ref());
    for _ in 0..60 {
        harness.step();
        if !harness.state().views.is_empty() {
            break;
        }
    }
    let incoming = || vec![("incoming.pdf".to_string(), fixture(1))];
    let label = |harness: &mut Harness<'static, SamlutPdfApp>| {
        let id = harness.state().views.first().map(|v| v.id).expect("a document");
        harness.state_mut().session.undo(id).expect("an edit to undo").to_string()
    };

    // A cancelled merge leaves nothing behind, so the ordinary insert after it stays ordinary.
    harness.state_mut().use_files(crate::workflows::files::FilePurpose::InsertPagesMerging, Vec::new());
    harness.state_mut().use_files(crate::workflows::files::FilePurpose::InsertPages, incoming());
    let ordinary = label(&mut harness);
    assert!(ordinary.contains("Insert pages from"), "{ordinary}");
    assert!(!ordinary.contains("merging"), "ordinary after a cancelled merge: {ordinary}");

    // And the merge, after that, is a merge.
    harness.state_mut().use_files(crate::workflows::files::FilePurpose::InsertPagesMerging, incoming());
    let merged = label(&mut harness);
    assert!(merged.contains("merging"), "{merged}");
}
/// The target-sheet purpose is per-request like the merge: a cancelled sheet cannot make the next
/// ordinary insert a sheet, one page goes in for a one-page template, and a wide template is refused
/// with the document untouched.
#[test]
fn a_target_sheet_request_does_not_leak_and_refuses_a_wide_template() {
    let a = fixture(2);
    let mut harness = tool_open_harness();
    let doc = tool_open_file("sheet-doc", "pdf", &a);
    harness.state_mut().open_path(doc.0.to_string_lossy().as_ref());
    for _ in 0..60 {
        harness.step();
        if !harness.state().views.is_empty() {
            break;
        }
    }
    let id = harness.state().views.first().map(|v| v.id).expect("a document");
    let pages = |harness: &Harness<'static, SamlutPdfApp>| harness.state().session.get(id).map_or(0, |d| d.info.pages.len());

    // A cancelled sheet, then an ordinary insert: the ordinary one must stay ordinary.
    harness.state_mut().use_files(crate::workflows::files::FilePurpose::InsertTargetSheet, Vec::new());
    harness.state_mut().use_files(crate::workflows::files::FilePurpose::InsertPages, vec![("in.pdf".to_string(), fixture(1))]);
    let label = harness.state_mut().session.undo(id).expect("an edit to undo").to_string();
    assert!(label.contains("Insert pages from"), "{label}");
    assert!(!label.contains("merg"), "ordinary after a cancelled sheet: {label}");
    let before = pages(&harness);

    // A one-page template: exactly one page, one undo, and the document is back.
    harness.state_mut().use_files(crate::workflows::files::FilePurpose::InsertTargetSheet, vec![("sheet.pdf".to_string(), fixture(1))]);
    assert_eq!(pages(&harness), before + 1, "the sheet added exactly one page");
    harness.state_mut().run_command("edit.undo");
    assert_eq!(pages(&harness), before, "one undo takes it back");

    // A two-page template is refused and changes nothing.
    harness.state_mut().use_files(crate::workflows::files::FilePurpose::InsertTargetSheet, vec![("wide.pdf".to_string(), fixture(2))]);
    assert_eq!(pages(&harness), before, "a wide template changed nothing");
}
/// The panel's Split action: a second sibling appears after the bookmark, one undo takes it back, and
/// a bookmark whose page is the last one is refused rather than cut past the end.
#[test]
fn splitting_from_the_bookmarks_panel_adds_one_sibling_and_undoes_once() {
    let a = fixture(3);
    let mut harness = tool_open_harness();
    let doc = tool_open_file("split-doc", "pdf", &a);
    harness.state_mut().open_path(doc.0.to_string_lossy().as_ref());
    for _ in 0..60 {
        harness.step();
        if !harness.state().views.is_empty() {
            break;
        }
    }
    let id = harness.state().views.first().map(|v| v.id).expect("a document");
    let titles = |harness: &Harness<'static, SamlutPdfApp>| {
        harness.state().session.get(id).map(|d| d.info.outline.iter().map(|b| b.title.clone()).collect::<Vec<_>>()).unwrap_or_default()
    };

    harness.state_mut().bookmark_action(crate::panels::BmAction::New);
    assert_eq!(titles(&harness).len(), 1, "the new bookmark is there to split");

    harness.state_mut().bookmark_action(crate::panels::BmAction::Split(vec![0]));
    let after = titles(&harness);
    assert_eq!(after.len(), 2, "one sibling was added: {after:?}");
    assert!(after[1].ends_with(" 2"), "the derived title carries the ordinal: {after:?}");

    harness.state_mut().run_command("edit.undo");
    assert_eq!(titles(&harness).len(), 1, "one undo takes the sibling back");
}

/// The panel Split shares the tool's plan, so it refuses what the tool refuses: a bookmark whose next
/// sibling is on the very next page covers a single page, and a parent with children. Both used to be
/// accepted by a total-pages-only check. An orphan is covered by the plan's own unit test.
#[test]
fn the_panel_split_refuses_a_one_page_bookmark_and_a_parent_with_children() {
    use pdfcraft_engine::Edit;
    let a = fixture(4);
    let mut harness = tool_open_harness();
    let doc = tool_open_file("panel-split-doc", "pdf", &a);
    harness.state_mut().open_path(doc.0.to_string_lossy().as_ref());
    for _ in 0..60 {
        harness.step();
        if !harness.state().views.is_empty() {
            break;
        }
    }
    let id = harness.state().views.first().map(|v| v.id).expect("a document");
    let titles = |harness: &Harness<'static, SamlutPdfApp>| {
        harness.state().session.get(id).map(|d| d.info.outline.iter().map(|b| b.title.clone()).collect::<Vec<_>>()).unwrap_or_default()
    };
    // "A" on the first page and "B" on the second: A covers one page only, so splitting A is refused.
    harness.state_mut().apply_edit(Edit::AddBookmark { parent: vec![], index: 0, title: "A".into(), page: 0, left: None, top: None });
    harness.state_mut().apply_edit(Edit::AddBookmark { parent: vec![], index: 1, title: "B".into(), page: 1, left: None, top: None });
    assert_eq!(titles(&harness), ["A", "B"]);
    harness.state_mut().bookmark_action(crate::panels::BmAction::Split(vec![0]));
    assert_eq!(titles(&harness), ["A", "B"], "a one-page bookmark was split anyway");

    // Give B a child: a parent with children is refused too. `titles` lists the top level, so the
    // child is read where it is.
    harness.state_mut().apply_edit(Edit::AddBookmark { parent: vec![1], index: 0, title: "Kid".into(), page: 3, left: None, top: None });
    let kids = |harness: &Harness<'static, SamlutPdfApp>| {
        harness.state().session.get(id).map_or(0, |d| d.info.outline.get(1).map_or(0, |b| b.children.len()))
    };
    assert_eq!(kids(&harness), 1, "B has a child");
    harness.state_mut().bookmark_action(crate::panels::BmAction::Split(vec![1]));
    assert_eq!(titles(&harness), ["A", "B"], "a parent with children was split anyway");
    assert_eq!(kids(&harness), 1, "and its child is untouched");

    // Something wide enough does split, in one undoable step: C sits on page 3 (zero-based 2) and is
    // the last bookmark, so it covers pages 3-4.
    harness.state_mut().apply_edit(Edit::AddBookmark { parent: vec![], index: 2, title: "C".into(), page: 2, left: None, top: None });
    harness.state_mut().bookmark_action(crate::panels::BmAction::Split(vec![2]));
    assert!(titles(&harness).contains(&"C 2".to_string()), "C, covering pages 3-4, split: {:?}", titles(&harness));
    harness.state_mut().run_command("edit.undo");
    assert_eq!(titles(&harness), ["A", "B", "C"], "one undo takes the sibling back");
}

/// The Note Summary window's own route: the command opens it, and the rows it shows come from the same
/// shared classification as the tool - Text and FreeText only, a present-but-empty author kept apart
/// from a missing one, and the whole raw content.
#[test]
fn the_note_summary_command_opens_and_its_rows_share_the_tool_rules() {
    use pdfcraft_render::Annotation;
    let a = fixture(1);
    let mut harness = tool_open_harness();
    let doc = tool_open_file("note-summary-doc", "pdf", &a);
    harness.state_mut().open_path(doc.0.to_string_lossy().as_ref());
    for _ in 0..60 {
        harness.step();
        if !harness.state().views.is_empty() {
            break;
        }
    }
    assert!(!harness.state().note_summary_open);
    harness.state_mut().run_command("summary.notes");
    assert!(harness.state().note_summary_open, "the command opens the window");

    let row = |subtype: &str, subject: Option<&str>, author_raw: Option<&str>, contents_raw: Option<&str>| Annotation {
        page: 1,
        subtype: subtype.into(),
        subject: subject.map(str::to_owned),
        author_raw: author_raw.map(str::to_owned),
        contents_raw: contents_raw.map(str::to_owned),
        ..Default::default()
    };
    let info = pdfcraft_render::DocInfo {
        annotations: vec![
            row("Text", Some("Sticky Note: keep"), Some("Ada"), Some("line\n")),
            row("FreeText", Some("Calculator Tape: 1+2"), None, Some("tape")),
            row("FreeText", Some("Status:Reviewed"), Some(""), Some("unprefixed")),
            row("Stamp", Some("Status:Reviewed"), Some("Bo"), Some("not a note")),
        ],
        ..Default::default()
    };
    let rows = crate::dialogs::note_summary_rows(&info);
    assert_eq!(rows.len(), 3, "a stamp is not a note: {rows:?}",);
    assert_eq!(rows[0].kind, "note");
    assert_eq!(rows[1].kind, "tape");
    assert_eq!(rows[2].kind, "unknown");
    assert_eq!(rows[0].contents, "line\n", "the raw content is kept");
    assert_eq!(rows[1].author, "(unknown)", "a missing author is named");
    assert_eq!(rows[2].author, "", "a present-but-empty author stays empty");
}

/// The Stamp Summary route: the command opens it, and the exported text carries each group and every
/// occurrence's page, date and author - the same shared rows the window shows.
#[test]
fn the_stamp_summary_command_opens_and_exports_the_shared_rows() {
    let a = fixture(1);
    let mut harness = tool_open_harness();
    let doc = tool_open_file("stamp-summary-doc", "pdf", &a);
    harness.state_mut().open_path(doc.0.to_string_lossy().as_ref());
    for _ in 0..60 {
        harness.step();
        if !harness.state().views.is_empty() {
            break;
        }
    }
    assert!(!harness.state().stamp_summary_open);
    harness.state_mut().run_command("summary.stamps");
    assert!(harness.state().stamp_summary_open, "the command opens the window");

    let groups = vec![
        pdfcraft_render::StampGroup {
            name: "Approved".into(),
            occurrences: vec![
                pdfcraft_render::StampOccurrence { page: 0, date: "2026-12-05".into(), author: "Ada".into() },
                pdfcraft_render::StampOccurrence { page: 1, date: String::new(), author: "(unknown)".into() },
            ],
        },
        pdfcraft_render::StampGroup { name: "(".to_string() + "unnamed)", occurrences: Vec::new() },
    ];
    let text = pdfcraft_render::stamp_summary_text(&groups);
    assert!(text.contains("2 stamp(s) in 2 group(s)"), "{text}");
    assert!(text.contains("Approved"), "{text}");
    assert!(text.contains("page 1") && text.contains("page 2"), "{text}");
    assert!(text.contains("Ada") && text.contains("(unknown)"), "{text}");
    assert!(text.contains("(unnamed)"), "{text}");
}

/// The export guard must recognise the same file through another spelling, or an export could land on
/// the document itself. Both paths are canonicalized, so `./name` and `name` are one file.
#[test]
fn the_stamp_export_guard_recognises_an_alias_of_the_document() {
    // Unique per test thread: two runs in one process must not share the alias fixture.
    let dir = std::env::temp_dir().join(format!("stamp-guard-{}-{:?}", std::process::id(), std::thread::current().id()));
    std::fs::create_dir_all(&dir).unwrap();
    let real = dir.join("stamps-src.pdf");
    std::fs::write(&real, b"x").unwrap();
    let alias = dir.join(".").join("stamps-src.pdf");
    let real_shown = real.to_string_lossy().into_owned();
    assert!(crate::dialogs::is_the_same_file(&real_shown, &alias), "an alias is the same file");
    let other = dir.join("elsewhere.txt");
    assert!(!crate::dialogs::is_the_same_file(&real_shown, &other));
    // A Windows-shape spelling: the canonicalized form and a case-changed one must still match.
    let canon = std::fs::canonicalize(&real).unwrap();
    assert!(crate::dialogs::is_the_same_file(&real_shown, &canon), "canonical alias");
    #[cfg(windows)]
    {
        let upper = canon.to_string_lossy().to_uppercase();
        assert!(crate::dialogs::is_the_same_file(&upper, &canon), "case-changed alias");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A group's own chevron toggles that group and leaves the others alone, which is what the forced
/// `open(Some(..))` used to break; Expand All / Collapse All is a one-shot, and an individual toggle
/// still works after it. Real stamps, real clicks.
#[test]
fn a_stamp_group_chevron_toggles_itself_and_expand_all_is_one_shot() {
    use pdfcraft_engine::{Edit, NewAnnotation, Shape, StampKind};
    let a = fixture(1);
    let mut harness = tool_open_harness();
    let doc = tool_open_file("stamp-chevron-doc", "pdf", &a);
    harness.state_mut().open_path(doc.0.to_string_lossy().as_ref());
    for _ in 0..60 {
        harness.step();
        if !harness.state().views.is_empty() {
            break;
        }
    }
    let id = harness.state().views.first().map(|v| v.id).expect("a document");
    let kinds: Vec<StampKind> = StampKind::ALL.into_iter().take(2).collect();
    for (i, kind) in kinds.into_iter().enumerate() {
        let x = 30.0 + i as f64 * 120.0;
        harness.state_mut().apply_edit(Edit::AddAnnotation(NewAnnotation {
            page: 0,
            shape: Shape::Stamp { rect: [x, 20.0, x + 80.0, 60.0], stamp: kind, by: None },
            style: Default::default(),
            contents: String::new(),
            author: format!("Reviewer{i}"),
        }));
        // The group key is the observed subject, so give each stamp its own: two groups.
        harness.state_mut().apply_edit(Edit::SetAnnotationInfo { page: 0, index: i, author: None, subject: Some(format!("Kind {i}")), icon: None });
    }
    harness.state_mut().run_command("summary.stamps");
    for _ in 0..10 {
        harness.step();
    }

    let groups = harness.state().session.get(id).map(|d| pdfcraft_render::stamp_summary(&d.info.annotations)).unwrap_or_default();
    assert_eq!(groups.len(), 2, "two stamp kinds make two groups");
    let label = |g: &pdfcraft_render::StampGroup| {
        let o = &g.occurrences[0];
        format!("page {} - {} - {}", o.page + 1, o.date, o.author)
    };
    let (first, second) = (groups[0].name.clone(), groups[1].name.clone());
    let (row_a, row_b) = (label(&groups[0]), label(&groups[1]));
    assert!(harness.query_by_label(&row_a).is_some(), "row_a visible: {row_a:?}");
    assert!(harness.query_by_label(&row_b).is_some(), "row_b visible: {row_b:?}");

    // Clicking one group's chevron hides that group and leaves the other alone.
    harness.get_by_label(&first).click();
    for _ in 0..10 {
        harness.step();
    }
    assert!(harness.query_by_label(&row_a).is_none(), "the clicked group hid");
    assert!(harness.query_by_label(&row_b).is_some(), "the other group stayed");
    // And it stays hidden on its own across frames.
    for _ in 0..10 {
        harness.step();
    }
    assert!(harness.query_by_label(&row_a).is_none(), "it stayed hidden");

    // Collapse All is a one-shot that hides both, and an individual click still works after it.
    harness.get_by_label("Collapse All").click();
    for _ in 0..10 {
        harness.step();
    }
    assert!(harness.query_by_label(&row_a).is_none() && harness.query_by_label(&row_b).is_none(), "both hidden");
    harness.get_by_label(&first).click();
    for _ in 0..10 {
        harness.step();
    }
    assert!(harness.query_by_label(&row_a).is_some(), "an individual toggle works after Collapse All");
    assert!(harness.query_by_label(&row_b).is_none(), "and only that one");

    // And Expand All is a one-shot too: it opens both, then an individual toggle still works.
    harness.get_by_label("Expand All").click();
    for _ in 0..10 {
        harness.step();
    }
    assert!(harness.query_by_label(&row_a).is_some() && harness.query_by_label(&row_b).is_some(), "both shown");
    harness.get_by_label(&second).click();
    for _ in 0..10 {
        harness.step();
    }
    assert!(harness.query_by_label(&row_b).is_none() && harness.query_by_label(&row_a).is_some(), "the second alone hid");
}
