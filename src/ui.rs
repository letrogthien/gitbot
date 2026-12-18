use gitbot::{
    gitlab::{ResourceKind, Todo},
    store::{Detail, Draft, Workspace},
    workflow::{Action, App},
};
use gtk::{gdk, gio, glib, pango, prelude::*};
use regex::Regex;
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, HashMap, HashSet},
    rc::Rc,
    sync::{LazyLock, mpsc},
    thread,
    time::{Duration, Instant},
};

const APP_ID: &str = "io.gitbot.Desktop";
const POLL_INTERVAL_SECS: u32 = 60;
const EVENT_DRAIN_MS: u64 = 80;
const MAX_BACKOFF_SHIFT: u32 = 4;

const CSS: &str = r#"
.sidebar-header {
    font-weight: 700;
    font-size: 13px;
}
.section-title {
    font-weight: 700;
    font-size: 13px;
}
.issue-title {
    font-weight: 700;
    font-size: 16px;
}
.dim-caption {
    opacity: 0.72;
    font-size: 12px;
}
.badge-error {
    color: #c01c28;
    font-weight: 700;
    font-size: 11px;
}
.badge-busy {
    color: #1c71d8;
    font-weight: 700;
    font-size: 11px;
}
.badge-paused {
    opacity: 0.65;
    font-size: 11px;
}
.badge-action {
    font-weight: 700;
    font-size: 11px;
}
.error-banner {
    background-color: rgba(192, 28, 40, 0.12);
    border: 1px solid rgba(192, 28, 40, 0.45);
    border-radius: 6px;
    padding: 8px 10px;
}
.status-banner {
    background-color: rgba(28, 113, 216, 0.10);
    border: 1px solid rgba(28, 113, 216, 0.35);
    border-radius: 6px;
    padding: 8px 10px;
}
.disclosure-banner {
    background-color: rgba(229, 165, 10, 0.14);
    border: 1px solid rgba(229, 165, 10, 0.55);
    border-radius: 6px;
    padding: 10px 12px;
}
.draft-view {
    font-family: monospace;
}
"#;

static MENTIONS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[^\w./-])@([A-Za-z0-9_.-]+)").expect("valid mention regex"));

type TargetKey = (u64, ResourceKind, u64);

enum UiEvent {
    WorkspacesLoaded {
        result: Result<Vec<Workspace>, String>,
        initial_sync: bool,
    },
    InboxLoaded {
        workspace_id: i64,
        result: Result<Vec<Todo>, String>,
    },
    DetailLoaded {
        workspace_id: i64,
        todo_id: u64,
        result: Result<Option<Detail>, String>,
    },
    PollDiscovered {
        workspace_id: i64,
        workspace_name: String,
        new: Vec<Todo>,
        notify: bool,
        inbox: Option<Vec<Todo>>,
    },
    PollFinished {
        workspace_id: i64,
        poll_error: Option<String>,
        auto_error: Option<String>,
        inbox: Option<Vec<Todo>>,
        updated_todo_ids: Vec<u64>,
        updated_targets: HashSet<TargetKey>,
    },
    ItemActionFinished {
        workspace_id: i64,
        todo_id: u64,
        result: Result<(), String>,
        detail: Result<Option<Detail>, String>,
    },
    AcceptFinished {
        workspace_id: i64,
        todo_id: u64,
        result: Result<(), String>,
        detail: Result<Option<Detail>, String>,
    },
}

#[derive(Default)]
struct AppState {
    workspaces: Vec<Workspace>,
    selected_workspace: Option<i64>,
    inboxes: HashMap<i64, Vec<Todo>>,
    selected_todo: Option<(i64, Todo)>,
    current_detail: Option<Detail>,
    detail_loading: bool,
    polling_workspaces: HashSet<i64>,
    busy_actions: HashMap<(i64, u64), String>,
    workspace_errors: HashMap<i64, String>,
    backoff_until: HashMap<i64, Instant>,
    consecutive_poll_failures: HashMap<i64, u32>,
    ai_disclosed_workspaces: HashSet<i64>,
}

impl AppState {
    fn account_profiles(&self, profile: &Workspace) -> impl Iterator<Item = &Workspace> {
        let base = profile.base.clone();
        let account_id = profile.account_id;
        self.workspaces
            .iter()
            .filter(move |w| w.base == base && w.account_id == account_id)
    }

    fn poll_profile(&self, profile: &Workspace) -> Option<&Workspace> {
        self.account_profiles(profile)
            .filter(|w| w.enabled)
            .min_by_key(|w| (w.project != 0, w.id))
    }

    fn account_is_polling(&self, profile: &Workspace) -> bool {
        self.account_profiles(profile)
            .any(|w| self.polling_workspaces.contains(&w.id))
    }

    fn account_profile_ids(&self, id: i64) -> Vec<i64> {
        self.workspace_by_id(id)
            .map(|w| self.account_profiles(&w).map(|w| w.id).collect())
            .unwrap_or_default()
    }

    fn selected_workspace_cloned(&self) -> Option<Workspace> {
        let id = self.selected_workspace?;
        self.workspaces.iter().find(|w| w.id == id).cloned()
    }

    fn workspace_by_id(&self, id: i64) -> Option<Workspace> {
        self.workspaces.iter().find(|w| w.id == id).cloned()
    }

    fn is_workspace_busy(&self, workspace_id: i64) -> bool {
        self.workspace_by_id(workspace_id)
            .is_some_and(|w| self.account_is_polling(&w))
            || self
                .busy_actions
                .keys()
                .any(|(ws_id, _)| *ws_id == workspace_id)
    }

    fn is_todo_busy(&self, workspace_id: i64, todo_id: u64) -> bool {
        self.busy_actions.contains_key(&(workspace_id, todo_id))
    }
}

struct Widgets {
    settings_button: gtk::Button,
    sync_button: gtk::Button,
    busy_spinner: gtk::Spinner,
    busy_label: gtk::Label,

    workspace_list: gtk::ListBox,

    workspace_title: gtk::Label,
    workspace_meta: gtk::Label,
    error_box: gtk::Box,
    error_label: gtk::Label,
    inbox_list: gtk::ListBox,

    detail_empty: gtk::Label,
    detail_container: gtk::Box,
    issue_title: gtk::Label,
    issue_link: gtk::LinkButton,
    issue_labels: gtk::Label,
    status_box: gtk::Box,
    status_label: gtk::Label,

    btn_read: gtk::Button,
    btn_summary: gtk::Button,
    btn_source: gtk::Button,
    btn_draft: gtk::Button,
    btn_export: gtk::Button,
    btn_retry_labels: gtk::Button,

    export_path_label: gtk::Label,
    summary_label: gtk::Label,
    source_label: gtk::Label,
    discussion_label: gtk::Label,

    draft_hint_label: gtk::Label,
    draft_comment_view: gtk::TextView,
    draft_mentions_label: gtk::Label,
    draft_add_entry: gtk::Entry,
    draft_remove_entry: gtk::Entry,
    draft_baseline_label: gtk::Label,
    accept_button: gtk::Button,
}

struct UiContext {
    app: App,
    gtk_app: gtk::Application,
    window: gtk::ApplicationWindow,
    tx: mpsc::Sender<UiEvent>,
    widgets: Widgets,
    state: RefCell<AppState>,
    suppress_selection: Cell<bool>,
}

pub fn run() -> glib::ExitCode {
    let core_app = match App::open() {
        Ok(app) => app,
        Err(err) => {
            eprintln!("gitbot: failed to initialize local store: {err:#}");
            return glib::ExitCode::FAILURE;
        }
    };

    let gtk_app = gtk::Application::builder().application_id(APP_ID).build();

    gtk_app.connect_activate(move |application| {
        if let Some(existing) = application.active_window() {
            existing.present();
            return;
        }
        install_css();
        build_ui(application, core_app.clone());
    });

    gtk_app.run()
}

fn install_css() {
    let provider = gtk::CssProvider::new();
    provider.load_from_data(CSS);
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

fn build_ui(gtk_app: &gtk::Application, app: App) {
    let window = gtk::ApplicationWindow::builder()
        .application(gtk_app)
        .title("GitLab Inbox")
        .default_width(1320)
        .default_height(820)
        .build();

    let header = gtk::HeaderBar::new();
    let add_button = gtk::Button::with_label("+ Profile");
    add_button.set_tooltip_text(Some(
        "Connect a GitLab account inbox or add an optional project source mapping",
    ));
    let settings_button = gtk::Button::with_label("Settings");
    settings_button.set_sensitive(false);
    let sync_button = gtk::Button::with_label("Sync");
    sync_button.set_tooltip_text(Some("Poll the selected GitLab account inbox now"));
    sync_button.set_sensitive(false);

    header.pack_start(&add_button);
    header.pack_start(&settings_button);
    header.pack_start(&sync_button);

    let busy_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    busy_box.set_valign(gtk::Align::Center);
    let busy_spinner = gtk::Spinner::new();
    busy_spinner.set_visible(false);
    let busy_label = gtk::Label::new(Some("Idle"));
    busy_label.add_css_class("dim-caption");
    busy_box.append(&busy_spinner);
    busy_box.append(&busy_label);
    header.pack_end(&busy_box);

    window.set_titlebar(Some(&header));

    // Left pane: Account / source profile sidebar
    let sidebar_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    sidebar_box.set_margin_top(8);
    sidebar_box.set_margin_bottom(8);
    sidebar_box.set_margin_start(8);
    sidebar_box.set_margin_end(8);
    sidebar_box.set_size_request(230, -1);

    let sidebar_heading = gtk::Label::new(Some("Accounts & Sources"));
    sidebar_heading.set_xalign(0.0);
    sidebar_heading.add_css_class("sidebar-header");
    sidebar_box.append(&sidebar_heading);

    let workspace_list = gtk::ListBox::new();
    workspace_list.set_selection_mode(gtk::SelectionMode::Single);
    workspace_list.set_show_separators(true);
    let ws_placeholder = gtk::Label::new(Some(
        "No accounts yet.\nClick '+ Profile' to connect a GitLab account or add a project source mapping.",
    ));
    ws_placeholder.set_wrap(true);
    ws_placeholder.add_css_class("dim-caption");
    ws_placeholder.set_margin_top(16);
    ws_placeholder.set_margin_start(8);
    ws_placeholder.set_margin_end(8);
    workspace_list.set_placeholder(Some(&ws_placeholder));

    let sidebar_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&workspace_list)
        .build();
    sidebar_box.append(&sidebar_scroll);

    // Middle pane: Account inbox header + isolated error banner + Inbox list
    let inbox_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    inbox_box.set_margin_top(8);
    inbox_box.set_margin_bottom(8);
    inbox_box.set_margin_start(8);
    inbox_box.set_margin_end(8);
    inbox_box.set_size_request(310, -1);

    let workspace_title = gtk::Label::new(Some("Select an account profile"));
    workspace_title.set_xalign(0.0);
    workspace_title.set_wrap(true);
    workspace_title.add_css_class("section-title");
    inbox_box.append(&workspace_title);

    let workspace_meta = gtk::Label::new(Some(""));
    workspace_meta.set_xalign(0.0);
    workspace_meta.set_wrap(true);
    workspace_meta.add_css_class("dim-caption");
    inbox_box.append(&workspace_meta);

    let error_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    error_box.add_css_class("error-banner");
    error_box.set_visible(false);
    let error_label = gtk::Label::new(None);
    error_label.set_xalign(0.0);
    error_label.set_wrap(true);
    error_label.set_selectable(true);
    error_label.set_hexpand(true);
    let dismiss_error_button = gtk::Button::with_label("Dismiss");
    dismiss_error_button.set_valign(gtk::Align::Start);
    error_box.append(&error_label);
    error_box.append(&dismiss_error_button);
    inbox_box.append(&error_box);

    let inbox_list = gtk::ListBox::new();
    inbox_list.set_selection_mode(gtk::SelectionMode::Single);
    inbox_list.set_show_separators(true);
    let inbox_placeholder = gtk::Label::new(Some(
        "No pending account To-Dos yet (issue assignments/mentions or MR mentions).",
    ));
    inbox_placeholder.set_wrap(true);
    inbox_placeholder.add_css_class("dim-caption");
    inbox_placeholder.set_margin_top(16);
    inbox_list.set_placeholder(Some(&inbox_placeholder));

    let inbox_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&inbox_list)
        .build();
    inbox_box.append(&inbox_scroll);

    // Right pane: Target discussion detail & Draft approval
    let detail_outer = gtk::Box::new(gtk::Orientation::Vertical, 10);
    detail_outer.set_margin_top(10);
    detail_outer.set_margin_bottom(12);
    detail_outer.set_margin_start(12);
    detail_outer.set_margin_end(12);

    let detail_empty = gtk::Label::new(Some(
        "Select a To-Do item from the Inbox to inspect details, run manual actions, or review a reply draft.",
    ));
    detail_empty.set_wrap(true);
    detail_empty.set_xalign(0.0);
    detail_empty.add_css_class("dim-caption");
    detail_empty.set_margin_top(24);
    detail_outer.append(&detail_empty);

    let detail_container = gtk::Box::new(gtk::Orientation::Vertical, 10);
    detail_container.set_visible(false);

    let issue_title = gtk::Label::new(None);
    issue_title.set_xalign(0.0);
    issue_title.set_wrap(true);
    issue_title.set_selectable(true);
    issue_title.add_css_class("issue-title");
    detail_container.append(&issue_title);

    let meta_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let issue_link = gtk::LinkButton::with_label("", "Open in GitLab");
    issue_link.set_halign(gtk::Align::Start);
    issue_link.set_visible(false);
    let issue_labels = gtk::Label::new(None);
    issue_labels.set_xalign(0.0);
    issue_labels.set_wrap(true);
    issue_labels.set_selectable(true);
    issue_labels.set_hexpand(true);
    issue_labels.add_css_class("dim-caption");
    meta_row.append(&issue_link);
    meta_row.append(&issue_labels);
    detail_container.append(&meta_row);

    let status_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    status_box.add_css_class("status-banner");
    status_box.set_visible(false);
    let status_label = gtk::Label::new(None);
    status_label.set_xalign(0.0);
    status_label.set_wrap(true);
    status_label.set_selectable(true);
    status_label.set_hexpand(true);
    status_box.append(&status_label);
    detail_container.append(&status_box);

    // Manual action buttons (two clean rows so narrow windows stay usable)
    let actions_row_1 = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let btn_read = gtk::Button::with_label("Load Details");
    let btn_summary = gtk::Button::with_label("Summarize (AI)");
    let btn_source = gtk::Button::with_label("Analyze Source (AI)");
    btn_source.set_tooltip_text(Some(
        "Run source analysis if a source profile is configured for this target's project",
    ));
    let btn_draft = gtk::Button::with_label("Draft Reply (AI)");
    actions_row_1.append(&btn_read);
    actions_row_1.append(&btn_summary);
    actions_row_1.append(&btn_source);
    actions_row_1.append(&btn_draft);
    detail_container.append(&actions_row_1);

    let actions_row_2 = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let btn_export = gtk::Button::with_label("Export Markdown");
    let btn_retry_labels = gtk::Button::with_label("Retry Labels");
    btn_retry_labels.set_tooltip_text(Some(
        "Retry only pending label updates without resending the comment",
    ));
    actions_row_2.append(&btn_export);
    actions_row_2.append(&btn_retry_labels);
    detail_container.append(&actions_row_2);

    // Export path
    let export_path_label = gtk::Label::new(Some("Markdown export: not exported yet."));
    export_path_label.set_xalign(0.0);
    export_path_label.set_wrap(true);
    export_path_label.set_selectable(true);
    export_path_label.add_css_class("dim-caption");
    detail_container.append(&export_path_label);

    // Summary section
    let summary_label = make_body_label("No summary yet.");
    detail_container.append(&make_section_frame("Summary", &summary_label));

    // Source analysis section
    let source_label = make_body_label("No source analysis yet.");
    detail_container.append(&make_section_frame("Source Analysis", &source_label));

    // Discussion section
    let discussion_label = make_body_label("Target content has not been loaded yet.");
    detail_container.append(&make_section_frame(
        "Description & Discussion",
        &discussion_label,
    ));

    // Draft & Approval section
    let draft_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    draft_box.set_margin_top(8);
    draft_box.set_margin_bottom(8);
    draft_box.set_margin_start(8);
    draft_box.set_margin_end(8);

    let draft_hint_label = gtk::Label::new(Some(
        "Local dry run only. Nothing is sent to GitLab until you click Accept & Send.",
    ));
    draft_hint_label.set_xalign(0.0);
    draft_hint_label.set_wrap(true);
    draft_hint_label.add_css_class("dim-caption");
    draft_box.append(&draft_hint_label);

    let draft_comment_view = gtk::TextView::new();
    draft_comment_view.set_wrap_mode(gtk::WrapMode::WordChar);
    draft_comment_view.set_top_margin(6);
    draft_comment_view.set_bottom_margin(6);
    draft_comment_view.set_left_margin(6);
    draft_comment_view.set_right_margin(6);
    draft_comment_view.add_css_class("draft-view");

    let draft_scroll = gtk::ScrolledWindow::builder()
        .has_frame(true)
        .min_content_height(130)
        .hexpand(true)
        .child(&draft_comment_view)
        .build();
    draft_box.append(&draft_scroll);

    let draft_mentions_label = gtk::Label::new(Some("Detected mentions: (none)"));
    draft_mentions_label.set_xalign(0.0);
    draft_mentions_label.set_wrap(true);
    draft_mentions_label.add_css_class("dim-caption");
    draft_box.append(&draft_mentions_label);

    let labels_grid = gtk::Grid::new();
    labels_grid.set_row_spacing(6);
    labels_grid.set_column_spacing(8);

    let add_lbl = gtk::Label::new(Some("Add labels:"));
    add_lbl.set_xalign(0.0);
    let draft_add_entry = gtk::Entry::new();
    draft_add_entry.set_hexpand(true);
    draft_add_entry.set_placeholder_text(Some("Comma-separated existing target project labels"));

    let remove_lbl = gtk::Label::new(Some("Remove labels:"));
    remove_lbl.set_xalign(0.0);
    let draft_remove_entry = gtk::Entry::new();
    draft_remove_entry.set_hexpand(true);
    draft_remove_entry.set_placeholder_text(Some("Comma-separated current labels to remove"));

    let baseline_lbl = gtk::Label::new(Some("Expected baseline:"));
    baseline_lbl.set_xalign(0.0);
    let draft_baseline_label = gtk::Label::new(Some("(none)"));
    draft_baseline_label.set_xalign(0.0);
    draft_baseline_label.set_wrap(true);
    draft_baseline_label.set_selectable(true);
    draft_baseline_label.add_css_class("dim-caption");

    labels_grid.attach(&add_lbl, 0, 0, 1, 1);
    labels_grid.attach(&draft_add_entry, 1, 0, 1, 1);
    labels_grid.attach(&remove_lbl, 0, 1, 1, 1);
    labels_grid.attach(&draft_remove_entry, 1, 1, 1, 1);
    labels_grid.attach(&baseline_lbl, 0, 2, 1, 1);
    labels_grid.attach(&draft_baseline_label, 1, 2, 1, 1);
    draft_box.append(&labels_grid);

    let accept_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let accept_note = gtk::Label::new(Some("Quick actions (lines starting with '/') are blocked."));
    accept_note.set_xalign(0.0);
    accept_note.set_hexpand(true);
    accept_note.set_wrap(true);
    accept_note.add_css_class("dim-caption");
    let accept_button = gtk::Button::with_label("Accept & Send");
    accept_button.add_css_class("suggested-action");
    accept_button.set_sensitive(false);
    accept_row.append(&accept_note);
    accept_row.append(&accept_button);
    draft_box.append(&accept_row);

    let draft_frame = gtk::Frame::new(Some("Reply Draft & Approval"));
    draft_frame.set_child(Some(&draft_box));
    detail_container.append(&draft_frame);

    detail_outer.append(&detail_container);

    let detail_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .hexpand(true)
        .vexpand(true)
        .child(&detail_outer)
        .build();

    // 3-pane layout: Sidebar | (Inbox | Detail)
    let right_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    right_paned.set_start_child(Some(&inbox_box));
    right_paned.set_end_child(Some(&detail_scroll));
    right_paned.set_resize_start_child(false);
    right_paned.set_shrink_start_child(false);
    right_paned.set_position(340);

    let main_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    main_paned.set_start_child(Some(&sidebar_box));
    main_paned.set_end_child(Some(&right_paned));
    main_paned.set_resize_start_child(false);
    main_paned.set_shrink_start_child(false);
    main_paned.set_position(250);

    window.set_child(Some(&main_paned));

    // Update detected @mentions whenever the user edits the draft comment buffer
    {
        let mentions_label = draft_mentions_label.clone();
        draft_comment_view.buffer().connect_changed(move |buffer| {
            let (start, end) = buffer.bounds();
            let text = buffer.text(&start, &end, false);
            mentions_label.set_text(&format_detected_mentions(&text));
        });
    }

    let (tx, rx) = mpsc::channel::<UiEvent>();

    let ctx = Rc::new(UiContext {
        app,
        gtk_app: gtk_app.clone(),
        window: window.clone(),
        tx,
        widgets: Widgets {
            settings_button: settings_button.clone(),
            sync_button: sync_button.clone(),
            busy_spinner,
            busy_label,
            workspace_list: workspace_list.clone(),
            workspace_title,
            workspace_meta,
            error_box,
            error_label,
            inbox_list: inbox_list.clone(),
            detail_empty,
            detail_container,
            issue_title,
            issue_link,
            issue_labels,
            status_box,
            status_label,
            btn_read: btn_read.clone(),
            btn_summary: btn_summary.clone(),
            btn_source: btn_source.clone(),
            btn_draft: btn_draft.clone(),
            btn_export: btn_export.clone(),
            btn_retry_labels: btn_retry_labels.clone(),
            export_path_label,
            summary_label,
            source_label,
            discussion_label,
            draft_hint_label,
            draft_comment_view,
            draft_mentions_label,
            draft_add_entry,
            draft_remove_entry,
            draft_baseline_label,
            accept_button: accept_button.clone(),
        },
        state: RefCell::new(AppState::default()),
        suppress_selection: Cell::new(false),
    });

    // Wire header actions
    {
        let ctx = Rc::clone(&ctx);
        add_button.connect_clicked(move |_| {
            ctx.open_workspace_dialog(Workspace::default());
        });
    }
    {
        let ctx = Rc::clone(&ctx);
        settings_button.connect_clicked(move |_| {
            let selected = ctx.state.borrow().selected_workspace_cloned();
            if let Some(ws) = selected {
                ctx.open_workspace_dialog(ws);
            }
        });
    }
    {
        let ctx = Rc::clone(&ctx);
        sync_button.connect_clicked(move |_| {
            let selected = ctx.state.borrow().selected_workspace_cloned();
            if let Some(ws) = selected {
                ctx.poll_workspace_now(ws);
            }
        });
    }
    {
        let ctx = Rc::clone(&ctx);
        dismiss_error_button.connect_clicked(move |_| {
            let selected = ctx.state.borrow().selected_workspace;
            if let Some(ws_id) = selected {
                ctx.state.borrow_mut().workspace_errors.remove(&ws_id);
                ctx.render_workspace_header_and_error();
                ctx.render_sidebar();
            }
        });
    }

    // Wire workspace sidebar selection
    {
        let ctx = Rc::clone(&ctx);
        workspace_list.connect_row_selected(move |_, row| {
            if ctx.suppress_selection.get() {
                return;
            }
            let Some(row) = row else {
                return;
            };
            let idx = row.index();
            if idx < 0 {
                return;
            }
            let next_ws = {
                let mut state = ctx.state.borrow_mut();
                let Some(ws) = state.workspaces.get(idx as usize).cloned() else {
                    return;
                };
                if state.selected_workspace == Some(ws.id) {
                    return;
                }
                state.selected_workspace = Some(ws.id);
                state.selected_todo = None;
                state.current_detail = None;
                state.detail_loading = false;
                ws
            };
            ctx.render_workspace_header_and_error();
            ctx.render_inbox();
            ctx.render_detail();
            ctx.load_inbox_async(next_ws);
        });
    }

    // Wire inbox row selection
    {
        let ctx = Rc::clone(&ctx);
        inbox_list.connect_row_selected(move |_, row| {
            if ctx.suppress_selection.get() {
                return;
            }
            let Some(row) = row else {
                return;
            };
            let idx = row.index();
            if idx < 0 {
                return;
            }
            let target = {
                let mut state = ctx.state.borrow_mut();
                let Some(ws) = state.selected_workspace_cloned() else {
                    return;
                };
                let Some(todo) = state
                    .inboxes
                    .get(&ws.id)
                    .and_then(|list| list.get(idx as usize))
                    .cloned()
                else {
                    return;
                };
                let todo_id = todo.id;
                state.selected_todo = Some((ws.id, todo));
                state.current_detail = None;
                state.detail_loading = true;
                (ws, todo_id)
            };
            ctx.render_detail();
            ctx.load_detail_async(target.0, target.1);
        });
    }

    // Wire manual item actions
    for (button, action) in [
        (btn_read, Action::Read),
        (btn_summary, Action::Summary),
        (btn_source, Action::Source),
        (btn_draft, Action::Draft),
        (btn_export, Action::Export),
        (btn_retry_labels, Action::RetryLabels),
    ] {
        let ctx = Rc::clone(&ctx);
        button.connect_clicked(move |_| {
            ctx.trigger_item_action(action);
        });
    }

    // Wire Accept & Send button
    {
        let ctx = Rc::clone(&ctx);
        accept_button.connect_clicked(move |_| {
            ctx.trigger_accept_draft();
        });
    }

    // Drain background worker results on GLib main loop
    {
        let ctx = Rc::clone(&ctx);
        glib::timeout_add_local(Duration::from_millis(EVENT_DRAIN_MS), move || {
            loop {
                match rx.try_recv() {
                    Ok(event) => ctx.handle_event(event),
                    Err(mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                    Err(mpsc::TryRecvError::Disconnected) => return glib::ControlFlow::Break,
                }
            }
        });
    }

    // Periodic non-overlapping per-workspace polling every 60 seconds
    {
        let ctx = Rc::clone(&ctx);
        glib::timeout_add_seconds_local(POLL_INTERVAL_SECS, move || {
            ctx.poll_enabled_workspaces(false);
            glib::ControlFlow::Continue
        });
    }

    // Load workspaces in background on startup and trigger initial sync
    ctx.load_workspaces_async(true);

    window.present();
}

impl UiContext {
    fn load_workspaces_async(self: &Rc<Self>, initial_sync: bool) {
        let app = self.app.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = app.workspaces().map_err(|err| format!("{err:#}"));
            let _ = tx.send(UiEvent::WorkspacesLoaded {
                result,
                initial_sync,
            });
        });
    }

    fn load_inbox_async(self: &Rc<Self>, ws: Workspace) {
        let app = self.app.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = app.inbox(&ws).map_err(|err| format!("{err:#}"));
            let _ = tx.send(UiEvent::InboxLoaded {
                workspace_id: ws.id,
                result,
            });
        });
    }

    fn load_detail_async(self: &Rc<Self>, ws: Workspace, todo_id: u64) {
        let app = self.app.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = app.details(&ws, todo_id).map_err(|err| format!("{err:#}"));
            let _ = tx.send(UiEvent::DetailLoaded {
                workspace_id: ws.id,
                todo_id,
                result,
            });
        });
    }

    fn poll_enabled_workspaces(self: &Rc<Self>, force: bool) {
        let now = Instant::now();
        let due: Vec<Workspace> = {
            let state = self.state.borrow();
            state
                .workspaces
                .iter()
                .filter(|ws| {
                    state
                        .poll_profile(ws)
                        .is_some_and(|leader| leader.id == ws.id)
                })
                .filter(|ws| !state.account_is_polling(ws))
                .filter(|ws| {
                    force
                        || state
                            .backoff_until
                            .get(&ws.id)
                            .is_none_or(|until| now >= *until)
                })
                .cloned()
                .collect()
        };

        for ws in due {
            self.spawn_workspace_poll(ws);
        }
    }

    fn poll_workspace_now(self: &Rc<Self>, ws: Workspace) {
        let leader = self.state.borrow().poll_profile(&ws).cloned();
        let Some(leader) = leader else {
            self.state.borrow_mut().workspace_errors.insert(
                ws.id,
                "Account monitoring is paused. Enable background sync in Settings to poll."
                    .to_owned(),
            );
            self.render_workspace_header_and_error();
            self.render_sidebar();
            return;
        };
        {
            let mut state = self.state.borrow_mut();
            state.backoff_until.remove(&leader.id);
            if state.account_is_polling(&leader) {
                return;
            }
        }
        self.spawn_workspace_poll(leader);
    }

    fn spawn_workspace_poll(self: &Rc<Self>, ws: Workspace) {
        {
            let mut state = self.state.borrow_mut();
            if state.account_is_polling(&ws) {
                return;
            }
            state.polling_workspaces.insert(ws.id);
        }
        self.render_busy_indicator();
        self.render_sidebar();

        let app = self.app.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let poll = match app.poll(&ws) {
                Ok(poll) => poll,
                Err(err) => {
                    let _ = tx.send(UiEvent::PollFinished {
                        workspace_id: ws.id,
                        poll_error: Some(format!("{err:#}")),
                        auto_error: None,
                        inbox: None,
                        updated_todo_ids: Vec::new(),
                        updated_targets: HashSet::new(),
                    });
                    return;
                }
            };

            let inbox_after_poll = app.inbox(&ws).ok();
            let new_events = poll.new;
            let _ = tx.send(UiEvent::PollDiscovered {
                workspace_id: ws.id,
                workspace_name: ws.name.clone(),
                new: new_events.clone(),
                notify: poll.notify,
                inbox: inbox_after_poll,
            });

            // Run Automatic once per distinct target (project_id, kind, iid), routed by stored todo.id.
            let mut updated_todo_ids = Vec::new();
            let mut updated_targets = HashSet::new();
            let mut auto_errors = Vec::new();
            for todo in dedup_automatic_todos(if poll.notify { &new_events } else { &[] }) {
                match app.action(&ws, todo.id, Action::Automatic) {
                    Ok(()) => {
                        updated_todo_ids.push(todo.id);
                        updated_targets.insert(todo_target_key(todo));
                    }
                    Err(err) => {
                        updated_todo_ids.push(todo.id);
                        updated_targets.insert(todo_target_key(todo));
                        auto_errors.push(format!("{}: {err:#}", format_todo_target(todo)));
                    }
                }
            }

            let inbox_after_auto = app.inbox(&ws).ok();
            let _ = tx.send(UiEvent::PollFinished {
                workspace_id: ws.id,
                poll_error: None,
                auto_error: (!auto_errors.is_empty()).then(|| auto_errors.join("\n")),
                inbox: inbox_after_auto,
                updated_todo_ids,
                updated_targets,
            });
        });
    }

    fn trigger_item_action(self: &Rc<Self>, action: Action) {
        let target = {
            let state = self.state.borrow();
            let Some(ws) = state.selected_workspace_cloned() else {
                return;
            };
            let Some((todo_ws_id, todo)) = state.selected_todo.as_ref() else {
                return;
            };
            if *todo_ws_id != ws.id || state.is_todo_busy(ws.id, todo.id) {
                return;
            }
            let needs_disclosure =
                is_ai_action(action) && !state.ai_disclosed_workspaces.contains(&ws.id);
            (ws, todo.clone(), needs_disclosure)
        };

        if target.2 {
            self.open_ai_disclosure_dialog(target.0, target.1, action);
        } else {
            self.spawn_item_action(target.0, target.1, action);
        }
    }

    fn spawn_item_action(self: &Rc<Self>, ws: Workspace, todo: Todo, action: Action) {
        let todo_id = todo.id;
        let label = format!(
            "{} {}...",
            action_display_name(action),
            format_todo_locator(&todo)
        );
        {
            let mut state = self.state.borrow_mut();
            if state.is_todo_busy(ws.id, todo_id) {
                return;
            }
            state.busy_actions.insert((ws.id, todo_id), label);
        }
        self.render_busy_indicator();
        self.render_sidebar();
        self.render_detail();

        let app = self.app.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = app
                .action(&ws, todo_id, action)
                .map_err(|err| format!("{err:#}"));
            let detail = app.details(&ws, todo_id).map_err(|err| format!("{err:#}"));
            let _ = tx.send(UiEvent::ItemActionFinished {
                workspace_id: ws.id,
                todo_id,
                result,
                detail,
            });
        });
    }

    fn trigger_accept_draft(self: &Rc<Self>) {
        let (ws, todo, expected_labels) = {
            let state = self.state.borrow();
            let Some(ws) = state.selected_workspace_cloned() else {
                return;
            };
            let Some((todo_ws_id, todo)) = state.selected_todo.as_ref() else {
                return;
            };
            if *todo_ws_id != ws.id || state.is_todo_busy(ws.id, todo.id) {
                return;
            }
            let Some(draft) = state.current_detail.as_ref().and_then(|d| d.draft.as_ref()) else {
                return;
            };
            (ws, todo.clone(), draft.expected_labels.clone())
        };

        let buffer = self.widgets.draft_comment_view.buffer();
        let (start, end) = buffer.bounds();
        let comment = buffer.text(&start, &end, false).to_string();
        let add = parse_label_list(&self.widgets.draft_add_entry.text());
        let remove = parse_label_list(&self.widgets.draft_remove_entry.text());

        let draft = Draft {
            comment,
            add,
            remove,
            expected_labels,
        };

        self.spawn_accept_draft(ws, todo, draft);
    }

    fn spawn_accept_draft(self: &Rc<Self>, ws: Workspace, todo: Todo, draft: Draft) {
        let todo_id = todo.id;
        {
            let mut state = self.state.borrow_mut();
            if state.is_todo_busy(ws.id, todo_id) {
                return;
            }
            state.busy_actions.insert(
                (ws.id, todo_id),
                format!(
                    "Sending approved reply for {}...",
                    format_todo_locator(&todo)
                ),
            );
        }
        self.render_busy_indicator();
        self.render_sidebar();
        self.render_detail();

        let app = self.app.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = app
                .accept(&ws, todo_id, draft)
                .map_err(|err| format!("{err:#}"));
            let detail = app.details(&ws, todo_id).map_err(|err| format!("{err:#}"));
            let _ = tx.send(UiEvent::AcceptFinished {
                workspace_id: ws.id,
                todo_id,
                result,
                detail,
            });
        });
    }

    fn handle_event(self: &Rc<Self>, event: UiEvent) {
        match event {
            UiEvent::WorkspacesLoaded {
                result,
                initial_sync,
            } => match result {
                Ok(workspaces) => {
                    let selected_ws = {
                        let mut state = self.state.borrow_mut();
                        state.workspaces = workspaces;
                        let keep_selected = state
                            .selected_workspace
                            .filter(|id| state.workspaces.iter().any(|w| w.id == *id));
                        state.selected_workspace =
                            keep_selected.or_else(|| state.workspaces.first().map(|w| w.id));
                        state.selected_workspace_cloned()
                    };
                    self.render_sidebar();
                    self.render_workspace_header_and_error();
                    self.render_inbox();
                    self.render_detail();
                    if let Some(ws) = selected_ws {
                        self.load_inbox_async(ws);
                    }
                    if initial_sync {
                        self.poll_enabled_workspaces(true);
                    }
                }
                Err(err) => {
                    self.widgets
                        .workspace_title
                        .set_text("Error loading profiles");
                    self.widgets.error_label.set_text(&err);
                    self.widgets.error_box.set_visible(true);
                }
            },

            UiEvent::InboxLoaded {
                workspace_id,
                result,
            } => {
                let is_selected = {
                    let mut state = self.state.borrow_mut();
                    match result {
                        Ok(todos) => {
                            state.inboxes.insert(workspace_id, todos);
                        }
                        Err(err) => {
                            state.workspace_errors.insert(workspace_id, err);
                        }
                    }
                    state.selected_workspace == Some(workspace_id)
                };
                self.render_sidebar();
                if is_selected {
                    self.render_workspace_header_and_error();
                    self.render_inbox();
                }
            }

            UiEvent::DetailLoaded {
                workspace_id,
                todo_id,
                result,
            } => {
                let matches_selection = {
                    let mut state = self.state.borrow_mut();
                    let matches = state
                        .selected_todo
                        .as_ref()
                        .is_some_and(|(ws_id, sel)| *ws_id == workspace_id && sel.id == todo_id);
                    if matches {
                        state.detail_loading = false;
                        match result {
                            Ok(detail) => state.current_detail = detail,
                            Err(err) => {
                                state.workspace_errors.insert(workspace_id, err);
                            }
                        }
                    }
                    matches
                };
                if matches_selection {
                    self.render_workspace_header_and_error();
                    self.render_detail();
                }
            }

            UiEvent::PollDiscovered {
                workspace_id,
                workspace_name,
                new,
                notify,
                inbox,
            } => {
                if notify {
                    for todo in &new {
                        self.send_todo_notification(workspace_id, &workspace_name, todo);
                    }
                }
                let is_selected = {
                    let mut state = self.state.borrow_mut();
                    let profiles = state.account_profile_ids(workspace_id);
                    if let Some(todos) = inbox {
                        for id in &profiles {
                            state.inboxes.insert(*id, todos.clone());
                        }
                    }
                    state
                        .selected_workspace
                        .is_some_and(|id| profiles.contains(&id))
                };
                self.render_sidebar();
                if is_selected {
                    self.render_inbox();
                }
            }

            UiEvent::PollFinished {
                workspace_id,
                poll_error,
                auto_error,
                inbox,
                updated_todo_ids,
                updated_targets,
            } => {
                let (is_selected, detail_to_refresh) = {
                    let mut state = self.state.borrow_mut();
                    state.polling_workspaces.remove(&workspace_id);
                    let profiles = state.account_profile_ids(workspace_id);

                    if let Some(todos) = inbox {
                        for id in &profiles {
                            state.inboxes.insert(*id, todos.clone());
                        }
                    }

                    if let Some(err) = poll_error {
                        let failures = state
                            .consecutive_poll_failures
                            .entry(workspace_id)
                            .and_modify(|n| *n = n.saturating_add(1))
                            .or_insert(1);
                        let backoff = compute_backoff(*failures);
                        state
                            .backoff_until
                            .insert(workspace_id, Instant::now() + backoff);
                        state.workspace_errors.insert(
                            workspace_id,
                            format!("{err} (backing off {}s)", backoff.as_secs()),
                        );
                    } else {
                        state.consecutive_poll_failures.remove(&workspace_id);
                        state.backoff_until.remove(&workspace_id);
                        if let Some(err) = auto_error {
                            state.workspace_errors.insert(workspace_id, err);
                        } else {
                            state.workspace_errors.remove(&workspace_id);
                        }
                    }

                    let is_selected = state
                        .selected_workspace
                        .is_some_and(|id| profiles.contains(&id));
                    let refresh = if is_selected {
                        state
                            .selected_todo
                            .as_ref()
                            .filter(|(ws_id, sel)| {
                                Some(*ws_id) == state.selected_workspace
                                    && (updated_todo_ids.contains(&sel.id)
                                        || updated_targets.contains(&todo_target_key(sel)))
                            })
                            .and_then(|(id, sel)| state.workspace_by_id(*id).map(|ws| (ws, sel.id)))
                    } else {
                        None
                    };
                    (is_selected, refresh)
                };

                self.render_busy_indicator();
                self.render_sidebar();
                if is_selected {
                    self.render_workspace_header_and_error();
                    self.render_inbox();
                }
                if let Some((ws, todo_id)) = detail_to_refresh {
                    self.load_detail_async(ws, todo_id);
                }
            }

            UiEvent::ItemActionFinished {
                workspace_id,
                todo_id,
                result,
                detail,
            } => {
                let (is_selected_ws, matches_todo) = {
                    let mut state = self.state.borrow_mut();
                    state.busy_actions.remove(&(workspace_id, todo_id));
                    match result {
                        Ok(()) => {
                            state.workspace_errors.remove(&workspace_id);
                        }
                        Err(err) => {
                            state.workspace_errors.insert(workspace_id, err);
                        }
                    }
                    let matches = state
                        .selected_todo
                        .as_ref()
                        .is_some_and(|(ws_id, sel)| *ws_id == workspace_id && sel.id == todo_id);
                    if matches {
                        match detail {
                            Ok(loaded) => state.current_detail = loaded,
                            Err(err) => {
                                state.workspace_errors.insert(workspace_id, err);
                            }
                        }
                    }
                    (state.selected_workspace == Some(workspace_id), matches)
                };

                self.render_busy_indicator();
                self.render_sidebar();
                if is_selected_ws {
                    self.render_workspace_header_and_error();
                }
                if matches_todo {
                    self.render_detail();
                }
            }

            UiEvent::AcceptFinished {
                workspace_id,
                todo_id,
                result,
                detail,
            } => {
                let (is_selected_ws, matches_todo) = {
                    let mut state = self.state.borrow_mut();
                    state.busy_actions.remove(&(workspace_id, todo_id));
                    match result {
                        Ok(()) => {
                            state.workspace_errors.remove(&workspace_id);
                        }
                        Err(err) => {
                            state.workspace_errors.insert(workspace_id, err);
                        }
                    }
                    let matches = state
                        .selected_todo
                        .as_ref()
                        .is_some_and(|(ws_id, sel)| *ws_id == workspace_id && sel.id == todo_id);
                    if matches {
                        match detail {
                            Ok(loaded) => state.current_detail = loaded,
                            Err(err) => {
                                state.workspace_errors.insert(workspace_id, err);
                            }
                        }
                    }
                    (state.selected_workspace == Some(workspace_id), matches)
                };

                self.render_busy_indicator();
                self.render_sidebar();
                if is_selected_ws {
                    self.render_workspace_header_and_error();
                }
                if matches_todo {
                    self.render_detail();
                }
            }
        }
    }

    fn send_todo_notification(&self, workspace_id: i64, workspace_name: &str, todo: &Todo) {
        let (title, body) = format_notification(workspace_name, todo);
        let notification = gio::Notification::new(&title);
        notification.set_body(Some(&body));
        let notification_id = format!("gitbot-ws-{workspace_id}-todo-{}", todo.id);
        self.gtk_app
            .send_notification(Some(&notification_id), &notification);
    }

    fn on_workspace_saved(self: &Rc<Self>, saved: Workspace, ai_acknowledged: bool) {
        {
            let mut state = self.state.borrow_mut();
            if let Some(existing) = state.workspaces.iter_mut().find(|w| w.id == saved.id) {
                *existing = saved.clone();
            } else {
                state.workspaces.push(saved.clone());
            }
            let changed_ws = state.selected_workspace != Some(saved.id);
            state.selected_workspace = Some(saved.id);
            if changed_ws {
                state.selected_todo = None;
                state.current_detail = None;
                state.detail_loading = false;
            }
            state.workspace_errors.remove(&saved.id);
            state.backoff_until.remove(&saved.id);
            state.consecutive_poll_failures.remove(&saved.id);
            if ai_acknowledged {
                state.ai_disclosed_workspaces.insert(saved.id);
            }
        }
        self.render_sidebar();
        self.render_workspace_header_and_error();
        self.render_inbox();
        self.render_detail();
        self.load_inbox_async(saved.clone());
        if saved.enabled {
            self.poll_workspace_now(saved);
        }
    }

    fn render_busy_indicator(&self) {
        let summary = {
            let state = self.state.borrow();
            if let Some(label) = state.busy_actions.values().next() {
                Some(label.clone())
            } else if !state.polling_workspaces.is_empty() {
                let count = state.polling_workspaces.len();
                if count == 1 {
                    let ws_id = *state.polling_workspaces.iter().next().unwrap();
                    let name = state
                        .workspace_by_id(ws_id)
                        .map(|w| w.name)
                        .unwrap_or_else(|| format!("Profile #{ws_id}"));
                    Some(format!("Syncing {name}..."))
                } else {
                    Some(format!("Syncing {count} profiles..."))
                }
            } else {
                None
            }
        };

        if let Some(text) = summary {
            self.widgets.busy_spinner.set_visible(true);
            self.widgets.busy_spinner.start();
            self.widgets.busy_label.set_text(&text);
        } else {
            self.widgets.busy_spinner.stop();
            self.widgets.busy_spinner.set_visible(false);
            self.widgets.busy_label.set_text("Idle");
        }
    }

    fn render_sidebar(&self) {
        struct RowData {
            id: i64,
            name: String,
            project: u64,
            enabled: bool,
            busy: bool,
            error: Option<String>,
            event_count: Option<usize>,
        }

        let (rows, selected_id) = {
            let state = self.state.borrow();
            let rows: Vec<RowData> = state
                .workspaces
                .iter()
                .map(|ws| RowData {
                    id: ws.id,
                    name: ws.name.clone(),
                    project: ws.project,
                    enabled: ws.enabled,
                    busy: state.is_workspace_busy(ws.id),
                    error: state.workspace_errors.get(&ws.id).cloned(),
                    event_count: state.inboxes.get(&ws.id).map(Vec::len),
                })
                .collect();
            (rows, state.selected_workspace)
        };

        self.suppress_selection.set(true);
        clear_list_box(&self.widgets.workspace_list);

        let mut row_to_select = None;
        for item in rows {
            let vbox = gtk::Box::new(gtk::Orientation::Vertical, 2);
            vbox.set_margin_top(6);
            vbox.set_margin_bottom(6);
            vbox.set_margin_start(6);
            vbox.set_margin_end(6);

            let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let title = gtk::Label::new(Some(&item.name));
            title.set_xalign(0.0);
            title.set_hexpand(true);
            title.set_ellipsize(pango::EllipsizeMode::End);
            top.append(&title);

            if !item.enabled {
                let paused = gtk::Label::new(Some("Paused"));
                paused.add_css_class("badge-paused");
                top.append(&paused);
            }
            vbox.append(&top);

            let bottom = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let mapping = format_project_mapping(item.project);
            let proj = gtk::Label::new(Some(&mapping));
            proj.set_xalign(0.0);
            proj.set_hexpand(true);
            proj.set_ellipsize(pango::EllipsizeMode::End);
            proj.add_css_class("dim-caption");
            bottom.append(&proj);

            if item.busy {
                let busy = gtk::Label::new(Some("Busy"));
                busy.add_css_class("badge-busy");
                bottom.append(&busy);
            } else if let Some(err) = &item.error {
                let err_badge = gtk::Label::new(Some("Error"));
                err_badge.add_css_class("badge-error");
                err_badge.set_tooltip_text(Some(err));
                bottom.append(&err_badge);
            } else if let Some(count) = item.event_count {
                let count_label = gtk::Label::new(Some(&format!("{count}")));
                count_label.add_css_class("dim-caption");
                bottom.append(&count_label);
            }
            vbox.append(&bottom);

            let row = gtk::ListBoxRow::new();
            row.set_child(Some(&vbox));
            if let Some(err) = &item.error {
                row.set_tooltip_text(Some(err));
            }
            self.widgets.workspace_list.append(&row);
            if selected_id == Some(item.id) {
                row_to_select = Some(row);
            }
        }

        if let Some(row) = row_to_select {
            self.widgets.workspace_list.select_row(Some(&row));
        }
        self.suppress_selection.set(false);
    }

    fn render_workspace_header_and_error(&self) {
        let (ws, leader, error) = {
            let state = self.state.borrow();
            let ws = state.selected_workspace_cloned();
            let leader = ws.as_ref().and_then(|w| state.poll_profile(w)).cloned();
            let error = ws
                .as_ref()
                .and_then(|w| state.workspace_errors.get(&w.id))
                .or_else(|| {
                    leader
                        .as_ref()
                        .and_then(|w| state.workspace_errors.get(&w.id))
                })
                .cloned();
            (ws, leader, error)
        };

        if let Some(ws) = ws {
            self.widgets.settings_button.set_sensitive(true);
            self.widgets.sync_button.set_sensitive(true);
            self.widgets
                .workspace_title
                .set_text(&format_workspace_heading(&ws));
            let state_text = leader.as_ref().map_or_else(
                || "Paused".into(),
                |w| format!("Monitoring via {} · Auto: {}", w.name, format_auto_flags(w)),
            );
            self.widgets.workspace_meta.set_text(&format!(
                "{} · {}\nAccount-wide inbox (issues & MR mentions). Profiles on the same account share this inbox without duplicate alerts.",
                ws.base, state_text
            ));
        } else {
            self.widgets.settings_button.set_sensitive(false);
            self.widgets.sync_button.set_sensitive(false);
            self.widgets
                .workspace_title
                .set_text("Select an account profile");
            self.widgets.workspace_meta.set_text("");
        }

        if let Some(err) = error {
            self.widgets.error_label.set_text(&err);
            self.widgets.error_box.set_visible(true);
        } else {
            self.widgets.error_label.set_text("");
            self.widgets.error_box.set_visible(false);
        }
    }

    fn render_inbox(&self) {
        let (todos, selected_todo_id) = {
            let state = self.state.borrow();
            let todos = state
                .selected_workspace
                .and_then(|id| state.inboxes.get(&id).cloned())
                .unwrap_or_default();
            let selected_todo_id = state.selected_todo.as_ref().map(|(_, todo)| todo.id);
            (todos, selected_todo_id)
        };

        self.suppress_selection.set(true);
        clear_list_box(&self.widgets.inbox_list);

        let mut row_to_select = None;
        for todo in todos {
            let vbox = gtk::Box::new(gtk::Orientation::Vertical, 3);
            vbox.set_margin_top(6);
            vbox.set_margin_bottom(6);
            vbox.set_margin_start(6);
            vbox.set_margin_end(6);

            let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let badge = gtk::Label::new(Some(&format!(
                "{} · {}",
                format_todo_action(&todo.action),
                todo.kind.display()
            )));
            badge.set_xalign(0.0);
            badge.set_hexpand(true);
            badge.set_ellipsize(pango::EllipsizeMode::End);
            badge.add_css_class("badge-action");
            top.append(&badge);

            let ts = gtk::Label::new(Some(&todo.created_at));
            ts.add_css_class("dim-caption");
            top.append(&ts);
            vbox.append(&top);

            let target = gtk::Label::new(Some(&format_todo_locator(&todo)));
            target.set_xalign(0.0);
            target.set_ellipsize(pango::EllipsizeMode::End);
            target.add_css_class("dim-caption");
            vbox.append(&target);

            let title = gtk::Label::new(Some(&todo.title));
            title.set_xalign(0.0);
            title.set_wrap(true);
            title.set_ellipsize(pango::EllipsizeMode::End);
            vbox.append(&title);

            let row = gtk::ListBoxRow::new();
            row.set_child(Some(&vbox));
            self.widgets.inbox_list.append(&row);

            if selected_todo_id == Some(todo.id) {
                row_to_select = Some(row);
            }
        }

        if let Some(row) = row_to_select {
            self.widgets.inbox_list.select_row(Some(&row));
        }
        self.suppress_selection.set(false);
    }

    fn render_detail(&self) {
        let (selected, detail, loading, todo_busy) = {
            let state = self.state.borrow();
            let selected = state.selected_todo.clone();
            let todo_busy = selected
                .as_ref()
                .is_some_and(|(ws_id, todo)| state.is_todo_busy(*ws_id, todo.id));
            (
                selected,
                state.current_detail.clone(),
                state.detail_loading,
                todo_busy,
            )
        };

        let Some((_, todo)) = selected else {
            self.widgets.detail_empty.set_visible(true);
            self.widgets.detail_container.set_visible(false);
            return;
        };

        self.widgets.detail_empty.set_visible(false);
        self.widgets.detail_container.set_visible(true);

        let can_act = !loading && !todo_busy;
        self.widgets.btn_read.set_sensitive(can_act);
        self.widgets.btn_summary.set_sensitive(can_act);
        self.widgets.btn_source.set_sensitive(can_act);
        self.widgets.btn_draft.set_sensitive(can_act);
        self.widgets
            .btn_export
            .set_sensitive(can_act && detail.is_some());

        let target_label = format_todo_target(&todo);

        if loading {
            self.widgets
                .issue_title
                .set_text(&format!("{target_label} — {} (Loading...)", todo.title));
            self.widgets.issue_link.set_visible(false);
            self.widgets.issue_labels.set_text("");
            self.widgets.status_box.set_visible(false);
            self.widgets.btn_retry_labels.set_sensitive(false);
            self.widgets.accept_button.set_sensitive(false);
            return;
        }

        if let Some(detail) = detail {
            self.widgets
                .issue_title
                .set_text(&format!("{target_label} — {}", detail.issue.title));

            if detail.issue.web_url.is_empty() {
                self.widgets.issue_link.set_visible(false);
            } else {
                self.widgets.issue_link.set_uri(&detail.issue.web_url);
                self.widgets.issue_link.set_visible(true);
            }

            if detail.issue.labels.is_empty() {
                self.widgets.issue_labels.set_text("Labels: (none)");
            } else {
                self.widgets
                    .issue_labels
                    .set_text(&format!("Labels: {}", detail.issue.labels.join(", ")));
            }

            if detail.status.is_empty() {
                self.widgets.status_box.set_visible(false);
            } else {
                self.widgets.status_label.set_text(&detail.status);
                self.widgets.status_box.set_visible(true);
            }

            let labels_pending = detail.labels_pending();
            self.widgets
                .btn_retry_labels
                .set_sensitive(can_act && labels_pending);
            if labels_pending {
                self.widgets
                    .btn_retry_labels
                    .add_css_class("suggested-action");
            } else {
                self.widgets
                    .btn_retry_labels
                    .remove_css_class("suggested-action");
            }

            if detail.export_path.is_empty() {
                self.widgets
                    .export_path_label
                    .set_text("Markdown export: not exported yet.");
            } else {
                self.widgets
                    .export_path_label
                    .set_text(&format!("Markdown export: {}", detail.export_path));
            }

            if detail.summary.is_empty() {
                self.widgets
                    .summary_label
                    .set_text("No summary yet. Click 'Summarize (AI)' to generate one.");
            } else {
                self.widgets.summary_label.set_text(&detail.summary);
            }

            if detail.source.is_empty() {
                self.widgets.source_label.set_text(
                    "No source analysis yet. Click 'Analyze Source (AI)' to run (requires a mapped source for this project).",
                );
            } else {
                self.widgets.source_label.set_text(&detail.source);
            }

            self.widgets
                .discussion_label
                .set_text(&format_discussion(&detail));

            if let Some(draft) = &detail.draft {
                self.widgets
                    .draft_comment_view
                    .buffer()
                    .set_text(&draft.comment);
                self.widgets
                    .draft_mentions_label
                    .set_text(&format_detected_mentions(&draft.comment));
                self.widgets.draft_add_entry.set_text(&draft.add.join(", "));
                self.widgets
                    .draft_remove_entry
                    .set_text(&draft.remove.join(", "));
                if draft.expected_labels.is_empty() {
                    self.widgets.draft_baseline_label.set_text("(none)");
                } else {
                    self.widgets
                        .draft_baseline_label
                        .set_text(&draft.expected_labels.join(", "));
                }

                let send_blocked = !detail.draft_editable();
                self.widgets.draft_comment_view.set_editable(!send_blocked);
                self.widgets.draft_add_entry.set_sensitive(!send_blocked);
                self.widgets.draft_remove_entry.set_sensitive(!send_blocked);
                self.widgets
                    .accept_button
                    .set_sensitive(can_act && !send_blocked);

                if send_blocked {
                    self.widgets
                        .draft_hint_label
                        .set_text(&format!("Draft delivery status: {}", detail.status));
                } else {
                    self.widgets.draft_hint_label.set_text(
                        "Local dry run only. Edit comment or labels below, then click Accept & Send to publish to GitLab.",
                    );
                }
            } else {
                self.widgets.draft_comment_view.buffer().set_text("");
                self.widgets
                    .draft_mentions_label
                    .set_text("Detected mentions: (none)");
                self.widgets.draft_add_entry.set_text("");
                self.widgets.draft_remove_entry.set_text("");
                self.widgets.draft_baseline_label.set_text("(none)");
                self.widgets.draft_comment_view.set_editable(false);
                self.widgets.draft_add_entry.set_sensitive(false);
                self.widgets.draft_remove_entry.set_sensitive(false);
                self.widgets.accept_button.set_sensitive(false);
                self.widgets.draft_hint_label.set_text(
                    "No reply draft yet. Click 'Draft Reply (AI)' to prepare a local preview before accepting.",
                );
            }
        } else {
            self.widgets
                .issue_title
                .set_text(&format!("{target_label} — {}", todo.title));
            self.widgets.issue_link.set_visible(false);
            self.widgets
                .issue_labels
                .set_text("Target details not loaded yet.");
            self.widgets.status_box.set_visible(false);
            self.widgets.btn_retry_labels.set_sensitive(false);
            self.widgets
                .btn_retry_labels
                .remove_css_class("suggested-action");
            self.widgets
                .export_path_label
                .set_text("Markdown export: load details first.");
            self.widgets
                .summary_label
                .set_text("Not run yet. Click 'Summarize (AI)' to fetch and summarize.");
            self.widgets.source_label.set_text(
                "Not run yet. Click 'Analyze Source (AI)' to analyze against a mapped source repository for this project.",
            );
            self.widgets.discussion_label.set_text(
                "Only To-Do metadata is stored locally. Click 'Load Details' to fetch the target description and discussion.",
            );
            self.widgets.draft_comment_view.buffer().set_text("");
            self.widgets
                .draft_mentions_label
                .set_text("Detected mentions: (none)");
            self.widgets.draft_add_entry.set_text("");
            self.widgets.draft_remove_entry.set_text("");
            self.widgets.draft_baseline_label.set_text("(none)");
            self.widgets.draft_comment_view.set_editable(false);
            self.widgets.draft_add_entry.set_sensitive(false);
            self.widgets.draft_remove_entry.set_sensitive(false);
            self.widgets.accept_button.set_sensitive(false);
            self.widgets.draft_hint_label.set_text(
                "No reply draft yet. Click 'Draft Reply (AI)' to prepare a local preview before accepting.",
            );
        }
    }

    fn open_ai_disclosure_dialog(self: &Rc<Self>, ws: Workspace, todo: Todo, action: Action) {
        let dialog = gtk::Window::builder()
            .title("AI Data Disclosure")
            .transient_for(&self.window)
            .modal(true)
            .default_width(500)
            .resizable(false)
            .build();

        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        content.set_margin_top(16);
        content.set_margin_bottom(16);
        content.set_margin_start(16);
        content.set_margin_end(16);

        let heading = gtk::Label::new(Some(&format!(
            "Run {} with local OpenCode?",
            action_display_name(action)
        )));
        heading.set_xalign(0.0);
        heading.add_css_class("section-title");
        content.append(&heading);

        let model_display = if ws.model.trim().is_empty() {
            "(not configured)"
        } else {
            ws.model.trim()
        };
        let extra = if matches!(action, Action::Source) {
            "Selected read-only source snippets from the matched project's configured repository and branch (if mapped) will also be included."
        } else {
            "No repository source code is fetched or sent for this step."
        };

        let notice_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        notice_box.add_css_class("disclosure-banner");
        let body = gtk::Label::new(Some(&format!(
            "Profile: {}\nTarget: {}\nOpenCode endpoint: {}\nConfigured model: {}\n\n\
             Although OpenCode runs locally on loopback, your configured model provider may be remote. \
             Target descriptions and discussion notes may be transmitted to that provider. {extra}\n\n\
             GitLab tokens are never sent to OpenCode, and the agent runs read-only without shell, file-write, or GitLab write access.",
            ws.name,
            format_todo_target(&todo),
            ws.endpoint,
            model_display
        )));
        body.set_xalign(0.0);
        body.set_wrap(true);
        notice_box.append(&body);
        content.append(&notice_box);

        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        buttons.set_halign(gtk::Align::End);
        let cancel_btn = gtk::Button::with_label("Cancel");
        let confirm_btn = gtk::Button::with_label("Understand & Run");
        confirm_btn.add_css_class("suggested-action");
        buttons.append(&cancel_btn);
        buttons.append(&confirm_btn);
        content.append(&buttons);

        dialog.set_child(Some(&content));

        {
            let dialog = dialog.clone();
            cancel_btn.connect_clicked(move |_| dialog.close());
        }
        {
            let ctx = Rc::clone(self);
            let dialog = dialog.clone();
            confirm_btn.connect_clicked(move |_| {
                ctx.state.borrow_mut().ai_disclosed_workspaces.insert(ws.id);
                dialog.close();
                ctx.spawn_item_action(ws.clone(), todo.clone(), action);
            });
        }

        dialog.present();
    }

    fn open_workspace_dialog(self: &Rc<Self>, initial: Workspace) {
        let is_new = initial.id == 0;
        let initial_had_ai = initial.auto_summary || initial.auto_source || initial.auto_draft;
        let dialog = gtk::Window::builder()
            .title(if is_new {
                "New Account / Source Profile"
            } else {
                "Account / Source Settings"
            })
            .transient_for(&self.window)
            .modal(true)
            .default_width(580)
            .default_height(680)
            .build();

        let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
        root.set_margin_top(14);
        root.set_margin_bottom(14);
        root.set_margin_start(14);
        root.set_margin_end(14);

        let intro = gtk::Label::new(Some(
            "Monitors all pending To-Dos for the GitLab account (issue assignments/mentions and MR mentions across all projects). \
             Project ID, source remote, and branch are optional and only map a repository for Source Analysis. \
             Multiple profiles for the same account share one Inbox without duplicate desktop alerts.",
        ));
        intro.set_xalign(0.0);
        intro.set_wrap(true);
        intro.add_css_class("dim-caption");
        root.append(&intro);

        let form = gtk::Grid::new();
        form.set_row_spacing(8);
        form.set_column_spacing(10);

        let name_entry = make_entry(&initial.name, "e.g. Work GitLab or Backend Source");
        let base_entry = make_entry(&initial.base, "https://gitlab.com");
        let project_text = if initial.project == 0 {
            String::new()
        } else {
            initial.project.to_string()
        };
        let project_entry = make_entry(
            &project_text,
            if is_new {
                "Optional: numeric project ID for source mapping (blank = account only)"
            } else {
                "No project mapped (account inbox only)"
            },
        );
        if !is_new {
            base_entry.set_sensitive(false);
            base_entry.set_tooltip_text(Some(
                "GitLab instance is fixed once created; add another profile for a different instance.",
            ));
            project_entry.set_sensitive(false);
            project_entry.set_tooltip_text(Some(
                "Project mapping ID is fixed once created; add another profile on the same account to map another project.",
            ));
        }

        let token_entry = gtk::PasswordEntry::new();
        token_entry.set_show_peek_icon(true);
        token_entry.set_hexpand(true);
        token_entry.set_placeholder_text(Some(if is_new {
            "GitLab personal access token (stored in Linux Secret Service)"
        } else {
            "Leave blank to keep existing keyring token"
        }));

        let enabled_switch = gtk::Switch::new();
        enabled_switch.set_active(initial.enabled);
        enabled_switch.set_halign(gtk::Align::Start);

        let remote_entry = make_entry(
            &initial.remote,
            "Optional: Git remote URL or local repo path (requires Project ID)",
        );
        let initial_branch_text = if is_new && initial.project == 0 && initial.remote.is_empty() {
            ""
        } else {
            initial.branch.as_str()
        };
        let branch_entry = make_entry(
            initial_branch_text,
            "Optional: branch name when source remote is set (default: main)",
        );
        if !is_new && initial.project == 0 && initial.remote.is_empty() {
            let tip = "Account-only profile has no Project ID. Add another profile with a Project ID to map a source repository.";
            remote_entry.set_sensitive(false);
            remote_entry.set_tooltip_text(Some(tip));
            branch_entry.set_sensitive(false);
            branch_entry.set_tooltip_text(Some(tip));
        }

        let export_entry = make_entry(
            &initial.export_dir,
            "Optional: absolute directory path (default: local app data)",
        );
        let endpoint_entry = make_entry(&initial.endpoint, "http://127.0.0.1:4096");
        let model_entry = make_entry(&initial.model, "Optional: provider/model");

        let rows: [(&str, gtk::Widget); 10] = [
            ("Display name:", name_entry.clone().upcast()),
            ("GitLab URL:", base_entry.clone().upcast()),
            ("Project ID (optional):", project_entry.clone().upcast()),
            ("GitLab token:", token_entry.clone().upcast()),
            ("Background sync:", enabled_switch.clone().upcast()),
            ("Source remote (optional):", remote_entry.clone().upcast()),
            ("Remote branch (optional):", branch_entry.clone().upcast()),
            ("Export directory:", export_entry.clone().upcast()),
            ("OpenCode endpoint:", endpoint_entry.clone().upcast()),
            ("OpenCode model:", model_entry.clone().upcast()),
        ];

        for (idx, (label_text, widget)) in rows.into_iter().enumerate() {
            let label = gtk::Label::new(Some(label_text));
            label.set_xalign(0.0);
            form.attach(&label, 0, idx as i32, 1, 1);
            form.attach(&widget, 1, idx as i32, 1, 1);
        }

        root.append(&form);

        let auto_frame = gtk::Frame::new(Some(
            "Account automation (account-only profile takes priority)",
        ));
        let auto_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        auto_box.set_margin_top(8);
        auto_box.set_margin_bottom(8);
        auto_box.set_margin_start(8);
        auto_box.set_margin_end(8);

        let auto_read = gtk::CheckButton::with_label("Auto-load target details");
        auto_read.set_active(initial.auto_read);
        let auto_summary = gtk::CheckButton::with_label("Auto-summarize target (AI / OpenCode)");
        auto_summary.set_active(initial.auto_summary);
        let auto_source = gtk::CheckButton::with_label(
            "Auto-analyze mapped source snapshot (AI / OpenCode; skipped if project has no mapped source)",
        );
        auto_source.set_active(initial.auto_source);
        let auto_draft = gtk::CheckButton::with_label(
            "Auto-draft local reply (AI / OpenCode; never auto-sends)",
        );
        auto_draft.set_active(initial.auto_draft);

        auto_box.append(&auto_read);
        auto_box.append(&auto_summary);
        auto_box.append(&auto_source);
        auto_box.append(&auto_draft);
        auto_frame.set_child(Some(&auto_box));
        root.append(&auto_frame);

        // AI Data Disclosure section (visible whenever any AI toggle is active)
        let disclosure_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        disclosure_box.add_css_class("disclosure-banner");
        let disclosure_text = gtk::Label::new(Some(
            "AI Data Disclosure: Local OpenCode may connect to a remote model provider. \
             When AI automation is enabled, descriptions and comments from any project in this account inbox, plus bounded read-only source snippets for mapped projects, may be sent to the configured provider. GitLab tokens are never sent to OpenCode.",
        ));
        disclosure_text.set_xalign(0.0);
        disclosure_text.set_wrap(true);
        let disclosure_check =
            gtk::CheckButton::with_label("I understand and acknowledge this AI data disclosure");
        disclosure_check.set_active(initial_had_ai && initial.global_ai_opt_in);
        disclosure_box.append(&disclosure_text);
        disclosure_box.append(&disclosure_check);
        disclosure_box.set_visible(initial_had_ai);
        root.append(&disclosure_box);

        {
            let auto_summary_c = auto_summary.clone();
            let auto_source_c = auto_source.clone();
            let auto_draft_c = auto_draft.clone();
            let disclosure_box_c = disclosure_box.clone();
            let disclosure_check_c = disclosure_check.clone();
            let init_summary = initial.auto_summary;
            let init_source = initial.auto_source;
            let init_draft = initial.auto_draft;

            let update_disclosure = move || {
                let any_ai = auto_summary_c.is_active()
                    || auto_source_c.is_active()
                    || auto_draft_c.is_active();
                disclosure_box_c.set_visible(any_ai);
                let newly_enabled = (auto_summary_c.is_active() && !init_summary)
                    || (auto_source_c.is_active() && !init_source)
                    || (auto_draft_c.is_active() && !init_draft);
                if newly_enabled {
                    disclosure_check_c.set_active(false);
                }
            };

            let u1 = update_disclosure.clone();
            auto_summary.connect_toggled(move |_| u1());
            let u2 = update_disclosure.clone();
            auto_source.connect_toggled(move |_| u2());
            let u3 = update_disclosure;
            auto_draft.connect_toggled(move |_| u3());
        }

        let dialog_error = gtk::Label::new(None);
        dialog_error.set_xalign(0.0);
        dialog_error.set_wrap(true);
        dialog_error.add_css_class("badge-error");
        dialog_error.set_visible(false);
        root.append(&dialog_error);

        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.set_halign(gtk::Align::End);
        let save_spinner = gtk::Spinner::new();
        save_spinner.set_visible(false);
        let cancel_btn = gtk::Button::with_label("Cancel");
        let save_btn = gtk::Button::with_label("Save");
        save_btn.add_css_class("suggested-action");
        footer.append(&save_spinner);
        footer.append(&cancel_btn);
        footer.append(&save_btn);
        root.append(&footer);

        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&root)
            .build();
        dialog.set_child(Some(&scroller));

        {
            let dialog = dialog.clone();
            cancel_btn.connect_clicked(move |_| dialog.close());
        }

        {
            let ctx = Rc::clone(self);
            let dialog = dialog.clone();
            let workspace_id = initial.id;
            save_btn.connect_clicked(move |btn| {
                let name = name_entry.text().trim().to_owned();
                let base = base_entry.text().trim().to_owned();
                let project_raw = project_entry.text().trim().to_owned();
                let token_raw = token_entry.text().to_string();
                let remote = remote_entry.text().trim().to_owned();
                let branch_raw = branch_entry.text().trim().to_owned();

                if name.is_empty() {
                    show_dialog_error(&dialog_error, "Display name is required.");
                    return;
                }
                if base.is_empty() {
                    show_dialog_error(&dialog_error, "GitLab instance URL is required.");
                    return;
                }
                let project = match parse_optional_project_id(&project_raw) {
                    Ok(project) => project,
                    Err(msg) => {
                        show_dialog_error(&dialog_error, msg);
                        return;
                    }
                };
                if project == 0 && !remote.is_empty() {
                    show_dialog_error(
                        &dialog_error,
                        "A source remote requires a Project ID. Leave Source remote blank for an account-only profile, or enter a numeric Project ID.",
                    );
                    return;
                }
                if workspace_id == 0 && token_raw.trim().is_empty() {
                    show_dialog_error(
                        &dialog_error,
                        "A GitLab personal access token is required to add an account profile.",
                    );
                    return;
                }

                let any_ai =
                    auto_summary.is_active() || auto_source.is_active() || auto_draft.is_active();
                if any_ai && !disclosure_check.is_active() {
                    show_dialog_error(
                        &dialog_error,
                        "Please acknowledge the AI data disclosure before enabling AI automation.",
                    );
                    return;
                }

                let branch = resolve_branch(&remote, &branch_raw);
                let workspace = Workspace {
                    id: workspace_id,
                    name,
                    base,
                    project,
                    account_id: 0,
                    enabled: enabled_switch.is_active(),
                    auto_read: auto_read.is_active(),
                    auto_summary: auto_summary.is_active(),
                    auto_source: auto_source.is_active(),
                    auto_draft: auto_draft.is_active(),
                    global_ai_opt_in: any_ai && disclosure_check.is_active(),
                    remote,
                    branch,
                    export_dir: export_entry.text().trim().to_owned(),
                    endpoint: endpoint_entry.text().trim().to_owned(),
                    model: model_entry.text().trim().to_owned(),
                };
                let token = (!token_raw.trim().is_empty()).then_some(token_raw);

                dialog_error.set_visible(false);
                btn.set_sensitive(false);
                cancel_btn.set_sensitive(false);
                save_spinner.set_visible(true);
                save_spinner.start();

                let (save_tx, save_rx) = mpsc::channel::<Result<Workspace, String>>();
                let app = ctx.app.clone();
                thread::spawn(move || {
                    let res = app.save(workspace, token).map_err(|err| format!("{err:#}"));
                    let _ = save_tx.send(res);
                });

                let ctx_c = Rc::clone(&ctx);
                let dialog_c = dialog.clone();
                let save_btn_c = btn.clone();
                let cancel_btn_c = cancel_btn.clone();
                let spinner_c = save_spinner.clone();
                let error_lbl_c = dialog_error.clone();
                let ai_acknowledged = any_ai && disclosure_check.is_active();

                glib::timeout_add_local(Duration::from_millis(50), move || {
                    match save_rx.try_recv() {
                        Ok(Ok(saved)) => {
                            spinner_c.stop();
                            spinner_c.set_visible(false);
                            dialog_c.close();
                            ctx_c.on_workspace_saved(saved, ai_acknowledged);
                            glib::ControlFlow::Break
                        }
                        Ok(Err(err)) => {
                            spinner_c.stop();
                            spinner_c.set_visible(false);
                            save_btn_c.set_sensitive(true);
                            cancel_btn_c.set_sensitive(true);
                            show_dialog_error(&error_lbl_c, &err);
                            glib::ControlFlow::Break
                        }
                        Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            spinner_c.stop();
                            spinner_c.set_visible(false);
                            save_btn_c.set_sensitive(true);
                            cancel_btn_c.set_sensitive(true);
                            show_dialog_error(
                                &error_lbl_c,
                                "Profile save worker terminated unexpectedly.",
                            );
                            glib::ControlFlow::Break
                        }
                    }
                });
            });
        }

        dialog.present();
    }
}

fn make_entry(value: &str, placeholder: &str) -> gtk::Entry {
    let entry = gtk::Entry::new();
    entry.set_text(value);
    entry.set_placeholder_text(Some(placeholder));
    entry.set_hexpand(true);
    entry
}

fn make_body_label(initial: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(initial));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_selectable(true);
    label.set_margin_top(8);
    label.set_margin_bottom(8);
    label.set_margin_start(8);
    label.set_margin_end(8);
    label
}

fn make_section_frame(title: &str, child: &impl IsA<gtk::Widget>) -> gtk::Frame {
    let frame = gtk::Frame::new(Some(title));
    frame.set_child(Some(child));
    frame
}

fn show_dialog_error(label: &gtk::Label, message: &str) {
    label.set_text(message);
    label.set_visible(true);
}

fn clear_list_box(list: &gtk::ListBox) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

fn is_ai_action(action: Action) -> bool {
    matches!(action, Action::Summary | Action::Source | Action::Draft)
}

fn action_display_name(action: Action) -> &'static str {
    match action {
        Action::Automatic => "Auto processing",
        Action::Read => "Loading discussion",
        Action::Summary => "Summarizing",
        Action::Source => "Analyzing source",
        Action::Draft => "Drafting reply",
        Action::Export => "Exporting Markdown",
        Action::RetryLabels => "Retrying labels",
    }
}

fn todo_target_key(todo: &Todo) -> (u64, ResourceKind, u64) {
    (todo.project_id, todo.kind, todo.iid)
}

fn dedup_automatic_todos(todos: &[Todo]) -> impl Iterator<Item = &Todo> {
    let mut seen = HashSet::new();
    todos
        .iter()
        .filter(move |todo| seen.insert(todo_target_key(todo)))
}

fn format_todo_locator(todo: &Todo) -> String {
    let prefix = match todo.kind {
        ResourceKind::Issue => '#',
        ResourceKind::MergeRequest => '!',
    };
    format!("Project {} · {prefix}{}", todo.project_id, todo.iid)
}

fn format_todo_target(todo: &Todo) -> String {
    format!("{} ({})", format_todo_locator(todo), todo.kind.display())
}

fn format_notification(workspace_name: &str, todo: &Todo) -> (String, String) {
    (
        format!("{} · {}", workspace_name, format_todo_target(todo)),
        format!("{}: {}", format_todo_action(&todo.action), todo.title),
    )
}

fn format_project_mapping(project: u64) -> String {
    if project == 0 {
        "Account only".into()
    } else {
        format!("Source project {project}")
    }
}

fn format_workspace_heading(ws: &Workspace) -> String {
    format!("{} · Account Inbox", ws.name)
}

fn parse_optional_project_id(text: &str) -> Result<u64, &'static str> {
    if text.trim().is_empty() {
        return Ok(0);
    }
    text.trim()
        .parse::<u64>()
        .ok()
        .filter(|id| (1..=i64::MAX as u64).contains(id))
        .ok_or("Enter a positive numeric Project ID or leave it blank.")
}

fn resolve_branch(remote: &str, branch: &str) -> String {
    if !remote.is_empty() && branch.trim().is_empty() {
        "main".into()
    } else {
        branch.trim().into()
    }
}

fn format_todo_action(action: &str) -> &str {
    match action {
        "assigned" => "Assigned",
        "mentioned" => "Mentioned",
        "directly_addressed" => "Directly addressed",
        other => other,
    }
}

fn format_auto_flags(ws: &Workspace) -> String {
    let mut flags = Vec::new();
    if ws.auto_read {
        flags.push("Read");
    }
    if ws.global_ai_opt_in && ws.auto_summary {
        flags.push("Summary");
    }
    if ws.global_ai_opt_in && ws.auto_source {
        flags.push("Source");
    }
    if ws.global_ai_opt_in && ws.auto_draft {
        flags.push("Draft");
    }
    if flags.is_empty() {
        "Off".to_owned()
    } else {
        flags.join(", ")
    }
}

fn format_discussion(detail: &Detail) -> String {
    let mut out = String::new();
    if detail.issue.description.trim().is_empty() {
        out.push_str("(No description)");
    } else {
        out.push_str(detail.issue.description.trim());
    }

    if detail.notes.is_empty() {
        out.push_str("\n\n— No discussion comments —");
    } else {
        for note in &detail.notes {
            out.push_str(&format!(
                "\n\n@{}:\n{}",
                note.author.username,
                note.body.trim()
            ));
        }
    }
    out
}

fn parse_label_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn extract_mentions(text: &str) -> Vec<String> {
    let mut set = BTreeSet::new();
    for cap in MENTIONS.captures_iter(text) {
        let user = cap[1].trim_end_matches('.');
        if !user.is_empty() {
            set.insert(format!("@{user}"));
        }
    }
    set.into_iter().collect()
}

fn format_detected_mentions(text: &str) -> String {
    let mentions = extract_mentions(text);
    if mentions.is_empty() {
        "Detected mentions: (none)".to_owned()
    } else {
        format!("Detected mentions: {}", mentions.join(", "))
    }
}

fn compute_backoff(failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(MAX_BACKOFF_SHIFT);
    Duration::from_secs(u64::from(POLL_INTERVAL_SECS) << shift)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_share_one_poller_per_instance_and_account() {
        let profile = Workspace {
            id: 1,
            account_id: 7,
            project: 42,
            ..Workspace::default()
        };
        let connection = Workspace {
            id: 2,
            project: 0,
            ..profile.clone()
        };
        let other_user = Workspace {
            id: 3,
            account_id: 8,
            ..connection.clone()
        };
        let other_instance = Workspace {
            id: 4,
            base: "https://gitlab.example.test".into(),
            ..connection.clone()
        };
        let mut state = AppState {
            workspaces: vec![
                profile.clone(),
                connection,
                other_user.clone(),
                other_instance.clone(),
            ],
            ..AppState::default()
        };
        assert_eq!(state.poll_profile(&profile).unwrap().id, 2);
        assert_eq!(state.account_profile_ids(1), vec![1, 2]);
        assert_eq!(state.poll_profile(&other_user).unwrap().id, 3);
        assert_eq!(state.poll_profile(&other_instance).unwrap().id, 4);
        state.polling_workspaces.insert(2);
        assert!(state.account_is_polling(&profile));
        assert!(!state.account_is_polling(&other_user));
        state.workspaces[1].enabled = false;
        assert_eq!(state.poll_profile(&profile).unwrap().id, 1);
    }

    #[test]
    fn displays_and_deduplicates_targets_by_project_kind_and_iid() {
        let mr = Todo {
            id: 10,
            project_id: 99,
            kind: ResourceKind::MergeRequest,
            iid: 4,
            title: "Review".into(),
            action: "mentioned".into(),
            created_at: String::new(),
        };
        let feed = [
            mr.clone(),
            Todo {
                id: 11,
                ..mr.clone()
            },
            Todo {
                id: 12,
                kind: ResourceKind::Issue,
                ..mr.clone()
            },
            Todo {
                id: 13,
                project_id: 100,
                ..mr.clone()
            },
        ];
        assert_eq!(
            dedup_automatic_todos(&feed)
                .map(|todo| todo.id)
                .collect::<Vec<_>>(),
            vec![10, 12, 13]
        );
        assert!(
            format_notification("Account", &mr)
                .0
                .contains("Project 99 · !4")
        );
        assert_eq!(parse_optional_project_id("  "), Ok(0));
        assert!(parse_optional_project_id("0").is_err());
    }

    #[test]
    fn parses_labels_and_mentions() {
        assert_eq!(
            parse_label_list(" bug , priority::high ,, triage "),
            vec!["bug", "priority::high", "triage"]
        );
        assert!(parse_label_list(" ,  ").is_empty());

        assert_eq!(
            extract_mentions("Hi @alice, cc @bob. See email test@example.com and @alice again."),
            vec!["@alice", "@bob"]
        );
        assert_eq!(
            format_detected_mentions("No mentions here"),
            "Detected mentions: (none)"
        );
    }

    #[test]
    fn computes_bounded_backoff() {
        assert_eq!(compute_backoff(1), Duration::from_secs(60));
        assert_eq!(compute_backoff(2), Duration::from_secs(120));
        assert_eq!(compute_backoff(5), Duration::from_secs(960));
        assert_eq!(compute_backoff(20), Duration::from_secs(960));
    }
}
