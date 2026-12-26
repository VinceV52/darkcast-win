use eframe::egui;

use crate::app::PaletteTheme;
use crate::config::{
    AliasEntry, ColorFormat, Config, HotkeySpec, ScreenshotFormat, SnippetEntry,
};
use crate::modules::ModuleStatus;
use crate::win32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Aliases,
    Hotkeys,
    Modules,
}

impl SettingsTab {
    const ALL: [Self; 4] = [Self::General, Self::Aliases, Self::Hotkeys, Self::Modules];

    fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Aliases => "Aliases",
            Self::Hotkeys => "Hotkeys",
            Self::Modules => "Modules",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingTarget {
    ToggleLauncher,
    ClipboardHistory,
    Screenshot,
    ColorPicker,
    Ocr,
    Emoji,
}

#[derive(Debug, Default)]
pub struct SettingsActions {
    pub config_changed: bool,
    pub start_at_login_toggled: Option<bool>,
    pub reindex_requested: bool,
    pub hotkeys_changed: Option<(String, String)>,
    pub screenshot_config_changed: bool,
    pub screenshot_hotkey_changed: Option<String>,
    pub color_picker_config_changed: bool,
    pub color_picker_hotkey_changed: Option<String>,
    pub ocr_hotkey_changed: Option<String>,
    pub emoji_config_changed: bool,
    pub emoji_hotkey_changed: Option<String>,
    pub bangs_config_changed: bool,
    pub snippets_config_changed: bool,
    pub module_toggled: Option<(&'static str, bool)>,
    pub close_settings: bool,
}

pub struct SettingsState {
    pub active_tab: SettingsTab,
    pub draft_keyword: String,
    pub draft_target: String,
    pub draft_label: String,
    pub editing_alias_idx: Option<usize>,
    pub focus_alias_keyword: bool,
    pub alias_error: Option<String>,
    pub alias_status: Option<String>,
    pub draft_scan_dir: String,
    pub scan_dir_error: Option<String>,
    pub draft_bang_trigger: String,
    pub draft_bang_url: String,
    pub bang_error: Option<String>,
    pub draft_snip_name: String,
    pub draft_snip_keyword: String,
    pub draft_snip_content: String,
    pub snippet_error: Option<String>,
    pub recording: Option<RecordingTarget>,
    pub hotkey_error: Option<String>,
    pub hotkey_status: Option<String>,
    pub screenshot_hotkey_error: Option<String>,
    pub screenshot_hotkey_status: Option<String>,
    pub color_picker_hotkey_error: Option<String>,
    pub color_picker_hotkey_status: Option<String>,
    pub ocr_hotkey_error: Option<String>,
    pub ocr_hotkey_status: Option<String>,
    pub emoji_hotkey_error: Option<String>,
    pub emoji_hotkey_status: Option<String>,
    pub startup_error: Option<String>,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self {
            active_tab: SettingsTab::General,
            draft_keyword: String::new(),
            draft_target: String::new(),
            draft_label: String::new(),
            editing_alias_idx: None,
            focus_alias_keyword: false,
            alias_error: None,
            alias_status: None,
            draft_scan_dir: String::new(),
            scan_dir_error: None,
            draft_bang_trigger: String::new(),
            draft_bang_url: String::new(),
            bang_error: None,
            draft_snip_name: String::new(),
            draft_snip_keyword: String::new(),
            draft_snip_content: String::new(),
            snippet_error: None,
            recording: None,
            hotkey_error: None,
            hotkey_status: None,
            screenshot_hotkey_error: None,
            screenshot_hotkey_status: None,
            color_picker_hotkey_error: None,
            color_picker_hotkey_status: None,
            ocr_hotkey_error: None,
            ocr_hotkey_status: None,
            emoji_hotkey_error: None,
            emoji_hotkey_status: None,
            startup_error: None,
        }
    }
}

impl SettingsState {
    pub fn reset_transient(&mut self) {
        self.recording = None;
        self.alias_error = None;
        self.alias_status = None;
        self.scan_dir_error = None;
        self.bang_error = None;
        self.snippet_error = None;
        self.hotkey_error = None;
        self.hotkey_status = None;
        self.screenshot_hotkey_error = None;
        self.screenshot_hotkey_status = None;
        self.color_picker_hotkey_error = None;
        self.color_picker_hotkey_status = None;
        self.ocr_hotkey_error = None;
        self.ocr_hotkey_status = None;
        self.emoji_hotkey_error = None;
        self.emoji_hotkey_status = None;
        self.startup_error = None;
        self.focus_alias_keyword = false;
    }

    pub fn clear_alias_draft(&mut self) {
        self.draft_keyword.clear();
        self.draft_target.clear();
        self.draft_label.clear();
        self.editing_alias_idx = None;
        self.alias_error = None;
    }

    /// Pre-fills the Aliases form from a right-clicked search result and focuses the keyword box.
    pub fn begin_alias_for_app(&mut self, label: String, target: String) {
        self.active_tab = SettingsTab::Aliases;
        self.reset_transient();
        self.draft_keyword.clear();
        self.draft_label = label;
        self.draft_target = target;
        self.editing_alias_idx = None;
        self.focus_alias_keyword = true;
    }

    /// Renders the in-palette Neo-Glass Settings view and returns any live side-effect actions.
    pub fn render(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        config: &mut Config,
        modules: &[ModuleStatus],
    ) -> SettingsActions {
        let mut actions = SettingsActions::default();

        if let Some(target) = self.recording {
            self.poll_hotkey_recording(ctx, config, target, &mut actions);
        }

        // Top tab bar + Back hint
        ui.horizontal(|ui| {
            ui.add_space(2.0);
            for tab in SettingsTab::ALL {
                let selected = self.active_tab == tab;
                let resp = render_tab_pill(ui, tab.label(), selected);
                if resp.clicked() {
                    self.active_tab = tab;
                    self.recording = None;
                    self.hotkey_error = None;
                    self.hotkey_status = None;
                    self.alias_error = None;
                    self.alias_status = None;
                }
                ui.add_space(4.0);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(2.0);
                let close_resp = ui.add(
                    egui::Button::new(
                        egui::RichText::new("Esc  Back")
                            .size(11.0)
                            .color(PaletteTheme::TEXT_SECONDARY),
                    )
                    .fill(PaletteTheme::CONTROL_SURFACE)
                    .stroke(egui::Stroke::NONE)
                    .corner_radius(egui::CornerRadius::same(6)),
                );
                if close_resp.clicked() {
                    actions.close_settings = true;
                }
            });
        });

        ui.add_space(8.0);
        ui.painter().hline(
            ui.available_rect_before_wrap().x_range(),
            ui.cursor().top(),
            egui::Stroke::new(1.0, PaletteTheme::SEPARATOR),
        );
        ui.add_space(10.0);

        let body_h = (ui.available_height() - 26.0).max(120.0);
        egui::ScrollArea::vertical()
            .id_salt("settings_body_scroll")
            .max_height(body_h)
            .auto_shrink([false, false])
            .show(ui, |ui| match self.active_tab {
                SettingsTab::General => self.render_general_tab(ui, config, &mut actions),
                SettingsTab::Aliases => self.render_aliases_tab(ui, config, &mut actions),
                SettingsTab::Hotkeys => self.render_hotkeys_tab(ui, config, &mut actions),
                SettingsTab::Modules => self.render_modules_tab(ui, config, modules, &mut actions),
            });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("Auto-saved to config.toml")
                    .size(11.0)
                    .color(PaletteTheme::TEXT_TERTIARY),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new("Open config.toml")
                                .size(11.0)
                                .color(PaletteTheme::TEXT_SECONDARY),
                        )
                        .fill(egui::Color32::TRANSPARENT)
                        .stroke(egui::Stroke::NONE),
                    )
                    .clicked()
                {
                    let _ = win32::shell_execute_open(&Config::config_path());
                }
            });
        });

        actions
    }

    fn poll_hotkey_recording(
        &mut self,
        ctx: &egui::Context,
        config: &Config,
        target: RecordingTarget,
        actions: &mut SettingsActions,
    ) {
        let mut recorded_combo: Option<String> = None;
        let mut cancelled = false;
        let mut missing_modifier = false;

        ctx.input(|i| {
            for ev in &i.events {
                if let egui::Event::Key {
                    key,
                    pressed: true,
                    repeat: false,
                    modifiers,
                    ..
                } = *ev
                {
                    if key == egui::Key::Escape && !modifiers.any() {
                        cancelled = true;
                        break;
                    }
                    if let Some(combo) = HotkeySpec::format_from_egui(modifiers, key) {
                        recorded_combo = Some(combo);
                        break;
                    } else if !modifiers.any() {
                        missing_modifier = true;
                    }
                }
            }
        });

        if cancelled {
            self.recording = None;
            match target {
                RecordingTarget::Screenshot => {
                    self.screenshot_hotkey_error = None;
                    self.screenshot_hotkey_status = None;
                }
                RecordingTarget::ColorPicker => {
                    self.color_picker_hotkey_error = None;
                    self.color_picker_hotkey_status = None;
                }
                RecordingTarget::Ocr => {
                    self.ocr_hotkey_error = None;
                    self.ocr_hotkey_status = None;
                }
                RecordingTarget::Emoji => {
                    self.emoji_hotkey_error = None;
                    self.emoji_hotkey_status = None;
                }
                RecordingTarget::ToggleLauncher | RecordingTarget::ClipboardHistory => {
                    self.hotkey_error = None;
                    self.hotkey_status = None;
                }
            }
        } else if let Some(combo) = recorded_combo {
            self.recording = None;
            match target {
                RecordingTarget::ToggleLauncher => {
                    self.hotkey_error = None;
                    actions.hotkeys_changed = Some((combo, config.modules.clipboard.hotkey.clone()));
                }
                RecordingTarget::ClipboardHistory => {
                    self.hotkey_error = None;
                    actions.hotkeys_changed = Some((config.general.hotkey.clone(), combo));
                }
                RecordingTarget::Screenshot => {
                    self.screenshot_hotkey_error = None;
                    actions.screenshot_hotkey_changed = Some(combo);
                }
                RecordingTarget::ColorPicker => {
                    self.color_picker_hotkey_error = None;
                    actions.color_picker_hotkey_changed = Some(combo);
                }
                RecordingTarget::Ocr => {
                    self.ocr_hotkey_error = None;
                    actions.ocr_hotkey_changed = Some(combo);
                }
                RecordingTarget::Emoji => {
                    self.emoji_hotkey_error = None;
                    actions.emoji_hotkey_changed = Some(combo);
                }
            }
        } else if missing_modifier {
            let msg = "Hold Alt, Ctrl, or Shift together with a key (Esc to cancel).".to_string();
            match target {
                RecordingTarget::Screenshot => self.screenshot_hotkey_error = Some(msg),
                RecordingTarget::ColorPicker => self.color_picker_hotkey_error = Some(msg),
                RecordingTarget::Ocr => self.ocr_hotkey_error = Some(msg),
                RecordingTarget::Emoji => self.emoji_hotkey_error = Some(msg),
                RecordingTarget::ToggleLauncher | RecordingTarget::ClipboardHistory => {
                    self.hotkey_error = Some(msg);
                }
            }
        }
    }

    fn render_general_tab(
        &mut self,
        ui: &mut egui::Ui,
        config: &mut Config,
        actions: &mut SettingsActions,
    ) {
        let mut start_at_login = config.general.start_at_login;
        if render_setting_toggle_row(
            ui,
            "Start at Login",
            "Automatically launch Darkcast in the tray when you sign in (HKCU Run, no UAC).",
            &mut start_at_login,
        ) {
            actions.start_at_login_toggled = Some(start_at_login);
        }

        if let Some(err) = &self.startup_error {
            ui.add_space(4.0);
            render_error_banner(ui, err);
        }

        ui.add_space(8.0);

        let mut show_loc = config.general.show_app_location;
        if render_setting_toggle_row(
            ui,
            "Show App Location Subtitle",
            "Display Start Menu or PATH folder location underneath each app title in search results.",
            &mut show_loc,
        ) {
            config.general.show_app_location = show_loc;
            actions.config_changed = true;
        }

        ui.add_space(8.0);

        let mut index_path = config.launcher.index_path_executables;
        if render_setting_toggle_row(
            ui,
            "Index PATH Executables",
            "Opt-in: also index CLI executables from system PATH directories (off by default to reduce clutter).",
            &mut index_path,
        ) {
            config.launcher.index_path_executables = index_path;
            actions.config_changed = true;
            actions.reindex_requested = true;
        }

        // Custom Scan Folders (for portable games & tools)
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("Custom Scan Folders (Portable Games & Tools)")
                    .size(11.5)
                    .strong()
                    .color(PaletteTheme::TEXT_TERTIARY),
            );
        });
        ui.add_space(5.0);

        let mut add_dir_triggered = false;
        egui::Frame::NONE
            .fill(PaletteTheme::CARD_FILL)
            .stroke(egui::Stroke::new(
                1.0,
                egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 20),
            ))
            .corner_radius(egui::CornerRadius::same(10))
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                let inner_w = ui.available_width().max(240.0);
                let input_w = (inner_w - 64.0).max(160.0);
                ui.horizontal(|ui| {
                    let resp = render_input_box(
                        ui,
                        "custom_scan_dir_input",
                        &mut self.draft_scan_dir,
                        r"Folder path (e.g. D:\Games\Portable)",
                        input_w,
                    );
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        add_dir_triggered = true;
                    }
                    ui.add_space(6.0);
                    if render_accent_button(ui, "Add").clicked() {
                        add_dir_triggered = true;
                    }
                });

                if let Some(err) = &self.scan_dir_error {
                    ui.add_space(6.0);
                    render_error_banner(ui, err);
                }

                if !config.custom_scan_dirs.is_empty() {
                    ui.add_space(8.0);
                    let mut remove_dir: Option<String> = None;
                    for dir in &config.custom_scan_dirs {
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(dir)
                                    .size(12.0)
                                    .color(PaletteTheme::TEXT_PRIMARY),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if render_subtle_button(ui, "Remove").clicked() {
                                        remove_dir = Some(dir.clone());
                                    }
                                },
                            );
                        });
                        ui.add_space(4.0);
                    }
                    if let Some(dir) = remove_dir
                        && config.remove_custom_scan_dir(&dir)
                    {
                        self.scan_dir_error = None;
                        actions.config_changed = true;
                        actions.reindex_requested = true;
                    }
                }
            });

        if add_dir_triggered {
            match config.add_custom_scan_dir(&self.draft_scan_dir) {
                Ok(()) => {
                    self.draft_scan_dir.clear();
                    self.scan_dir_error = None;
                    actions.config_changed = true;
                    actions.reindex_requested = true;
                }
                Err(err) => {
                    self.scan_dir_error = Some(err);
                }
            }
        }

        // Hidden Apps list with one-click Unhide buttons.
        if !config.hidden_apps.is_empty() {
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(format!("Hidden Apps ({})", config.hidden_apps.len()))
                        .size(11.5)
                        .strong()
                        .color(PaletteTheme::TEXT_TERTIARY),
                );
            });
            ui.add_space(5.0);

            let mut to_unhide: Option<String> = None;
            for hidden in &config.hidden_apps {
                egui::Frame::NONE
                    .fill(PaletteTheme::CARD_FILL)
                    .stroke(egui::Stroke::new(
                        1.0,
                        egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 18),
                    ))
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(hidden)
                                    .size(12.5)
                                    .color(PaletteTheme::TEXT_PRIMARY),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if render_subtle_button(ui, "Unhide").clicked() {
                                        to_unhide = Some(hidden.clone());
                                    }
                                },
                            );
                        });
                    });
                ui.add_space(4.0);
            }

            if let Some(name) = to_unhide
                && config.unhide_app(&name)
            {
                actions.config_changed = true;
            }
        }
    }

    fn render_aliases_tab(
        &mut self,
        ui: &mut egui::Ui,
        config: &mut Config,
        actions: &mut SettingsActions,
    ) {
        let mut submit_triggered = false;

        // Clean 3-row stacked form card so inputs never clip or push the Save button off-screen.
        egui::Frame::NONE
            .fill(PaletteTheme::CARD_FILL)
            .stroke(egui::Stroke::new(1.0, PaletteTheme::CARD_STROKE))
            .corner_radius(egui::CornerRadius::same(10))
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                let inner_w = ui.available_width().max(260.0);

                // Row 1: Keyword + Optional Label
                let kw_w = 148.0_f32;
                let lbl_w = (inner_w - kw_w - 8.0).max(100.0);
                ui.horizontal(|ui| {
                    let kw_resp = render_input_box(
                        ui,
                        "alias_draft_keyword",
                        &mut self.draft_keyword,
                        "Keyword (e.g. gh, obs)",
                        kw_w,
                    );
                    if self.focus_alias_keyword {
                        kw_resp.request_focus();
                        if kw_resp.has_focus() {
                            self.focus_alias_keyword = false;
                        }
                    }
                    if kw_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        submit_triggered = true;
                    }

                    ui.add_space(8.0);

                    let lbl_resp = render_input_box(
                        ui,
                        "alias_draft_label",
                        &mut self.draft_label,
                        "Label (optional, e.g. GitHub)",
                        lbl_w,
                    );
                    if lbl_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        submit_triggered = true;
                    }
                });

                ui.add_space(6.0);

                // Row 2: Full-width Target input (URL, local folder, file, or app path)
                let tgt_resp = render_input_box(
                    ui,
                    "alias_draft_target",
                    &mut self.draft_target,
                    "Target URL, folder, or app path (e.g. https://github.com or C:\\Projects)",
                    inner_w,
                );
                if tgt_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit_triggered = true;
                }

                ui.add_space(8.0);

                // Row 3: Status/hint on left, Save/Add (+ Cancel) button right-aligned
                ui.horizontal(|ui| {
                    if let Some(err) = &self.alias_error {
                        ui.label(
                            egui::RichText::new(err)
                                .size(11.5)
                                .color(egui::Color32::from_rgb(252, 165, 165)),
                        );
                    } else if let Some(ok) = &self.alias_status {
                        ui.label(
                            egui::RichText::new(ok)
                                .size(11.5)
                                .color(PaletteTheme::CALC_ACCENT),
                        );
                    } else {
                        ui.label(
                            egui::RichText::new("Supports URLs, folders, files, or apps")
                                .size(11.0)
                                .color(PaletteTheme::TEXT_TERTIARY),
                        );
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let submit_label = if self.editing_alias_idx.is_some() {
                            "Save Alias"
                        } else {
                            "Add Alias"
                        };
                        if render_accent_button(ui, submit_label).clicked() {
                            submit_triggered = true;
                        }

                        if self.editing_alias_idx.is_some()
                            || !self.draft_keyword.is_empty()
                            || !self.draft_target.is_empty()
                            || !self.draft_label.is_empty()
                        {
                            ui.add_space(6.0);
                            let cancel_lbl = if self.editing_alias_idx.is_some() {
                                "Cancel"
                            } else {
                                "Clear"
                            };
                            if render_subtle_button(ui, cancel_lbl).clicked() {
                                self.clear_alias_draft();
                                self.alias_status = None;
                            }
                        }
                    });
                });
            });

        if submit_triggered {
            self.submit_alias(config, actions);
        }

        ui.add_space(10.0);

        if config.aliases.is_empty() {
            ui.add_space(12.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    egui::RichText::new(
                        "No custom aliases yet — add one above or right-click any app in search.",
                    )
                    .size(12.0)
                    .color(PaletteTheme::TEXT_TERTIARY),
                );
            });
            return;
        }

        let mut edit_req: Option<usize> = None;
        let mut delete_req: Option<usize> = None;

        for (idx, alias) in config.aliases.iter().enumerate() {
            let is_editing = self.editing_alias_idx == Some(idx);
            let frame_fill = if is_editing {
                PaletteTheme::ROW_SELECTED
            } else {
                PaletteTheme::CARD_FILL
            };
            let frame_stroke = if is_editing {
                PaletteTheme::ROW_SELECTED_STROKE
            } else {
                egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 18)
            };

            egui::Frame::NONE
                .fill(frame_fill)
                .stroke(egui::Stroke::new(1.0, frame_stroke))
                .corner_radius(egui::CornerRadius::same(9))
                .inner_margin(egui::Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        egui::Frame::NONE
                            .fill(egui::Color32::from_rgba_unmultiplied_const(200, 16, 46, 54))
                            .stroke(egui::Stroke::new(
                                1.0,
                                egui::Color32::from_rgba_unmultiplied_const(230, 48, 72, 90),
                            ))
                            .corner_radius(egui::CornerRadius::same(6))
                            .inner_margin(egui::Margin::symmetric(7, 2))
                            .show(ui, |ui| {
                                ui.label(
                                    egui::RichText::new(&alias.keyword)
                                        .size(12.0)
                                        .monospace()
                                        .strong()
                                        .color(PaletteTheme::TEXT_PRIMARY),
                                );
                            });

                        ui.add_space(8.0);

                        ui.vertical(|ui| {
                            if !alias.label.trim().is_empty() {
                                ui.label(
                                    egui::RichText::new(&alias.label)
                                        .size(12.5)
                                        .color(PaletteTheme::TEXT_PRIMARY),
                                );
                            }
                            let max_chars = 50;
                            let truncated: String = if alias.target.chars().count() > max_chars {
                                format!(
                                    "{}…",
                                    alias.target.chars().take(max_chars).collect::<String>()
                                )
                            } else {
                                alias.target.clone()
                            };
                            ui.label(
                                egui::RichText::new(truncated)
                                    .size(11.0)
                                    .color(PaletteTheme::TEXT_TERTIARY),
                            );
                        });

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if render_subtle_button(ui, "Delete").clicked() {
                                delete_req = Some(idx);
                            }
                            ui.add_space(4.0);
                            if render_subtle_button(ui, "Edit").clicked() {
                                edit_req = Some(idx);
                            }
                        });
                    });
                });
            ui.add_space(5.0);
        }

        if let Some(idx) = edit_req
            && let Some(alias) = config.aliases.get(idx)
        {
            self.draft_keyword = alias.keyword.clone();
            self.draft_target = alias.target.clone();
            self.draft_label = alias.label.clone();
            self.editing_alias_idx = Some(idx);
            self.alias_error = None;
            self.alias_status = None;
            self.focus_alias_keyword = true;
        }

        if let Some(idx) = delete_req
            && idx < config.aliases.len()
        {
            config.aliases.remove(idx);
            if self.editing_alias_idx == Some(idx) {
                self.clear_alias_draft();
            } else if let Some(ed) = self.editing_alias_idx
                && ed > idx
            {
                self.editing_alias_idx = Some(ed - 1);
            }
            self.alias_status = Some("Alias deleted.".to_string());
            actions.config_changed = true;
        }
    }

    fn submit_alias(&mut self, config: &mut Config, actions: &mut SettingsActions) {
        let keyword = self.draft_keyword.trim().to_string();
        let target = self.draft_target.trim().to_string();
        let label = self.draft_label.trim().to_string();

        if keyword.is_empty() {
            self.alias_status = None;
            self.alias_error = Some("Keyword cannot be empty.".to_string());
            return;
        }
        if target.is_empty() {
            self.alias_status = None;
            self.alias_error = Some("Target cannot be empty.".to_string());
            return;
        }

        let duplicate = config.aliases.iter().enumerate().any(|(i, existing)| {
            Some(i) != self.editing_alias_idx && existing.keyword.eq_ignore_ascii_case(&keyword)
        });
        if duplicate {
            self.alias_status = None;
            self.alias_error = Some(format!("An alias for '{keyword}' already exists."));
            return;
        }

        let entry = AliasEntry {
            keyword: keyword.clone(),
            target,
            label,
        };
        if let Some(idx) = self.editing_alias_idx
            && idx < config.aliases.len()
        {
            config.aliases[idx] = entry;
            self.alias_status = Some(format!("Updated alias '{keyword}'."));
        } else {
            config.aliases.push(entry);
            self.alias_status = Some(format!("Saved alias '{keyword}'."));
        }

        self.clear_alias_draft();
        actions.config_changed = true;
    }

    fn render_hotkeys_tab(
        &mut self,
        ui: &mut egui::Ui,
        config: &Config,
        actions: &mut SettingsActions,
    ) {
        self.render_hotkey_row(
            ui,
            "Toggle Launcher",
            "Global shortcut to summon or hide Darkcast from any app.",
            &config.general.hotkey,
            RecordingTarget::ToggleLauncher,
            false,
            config,
            actions,
        );

        ui.add_space(8.0);

        let cb_subtitle = if config.modules.clipboard.enabled {
            "Optional global shortcut to open Clipboard History directly."
        } else {
            "Clipboard History is currently disabled in the Modules tab."
        };
        self.render_hotkey_row(
            ui,
            "Clipboard History",
            cb_subtitle,
            &config.modules.clipboard.hotkey,
            RecordingTarget::ClipboardHistory,
            true,
            config,
            actions,
        );

        if let Some(err) = &self.hotkey_error {
            ui.add_space(8.0);
            render_error_banner(ui, err);
        } else if let Some(ok) = &self.hotkey_status {
            ui.add_space(8.0);
            egui::Frame::NONE
                .fill(egui::Color32::from_rgba_unmultiplied_const(52, 211, 153, 24))
                .stroke(egui::Stroke::new(
                    1.0,
                    egui::Color32::from_rgba_unmultiplied_const(52, 211, 153, 80),
                ))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(ok)
                            .size(12.0)
                            .color(PaletteTheme::CALC_ACCENT),
                    );
                });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_hotkey_row(
        &mut self,
        ui: &mut egui::Ui,
        title: &str,
        subtitle: &str,
        current_value: &str,
        target: RecordingTarget,
        allow_clear: bool,
        config: &Config,
        actions: &mut SettingsActions,
    ) {
        let is_recording = self.recording == Some(target);
        let border = if is_recording {
            PaletteTheme::ACCENT
        } else {
            egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 20)
        };

        egui::Frame::NONE
            .fill(PaletteTheme::CARD_FILL)
            .stroke(egui::Stroke::new(1.0, border))
            .corner_radius(egui::CornerRadius::same(10))
            .inner_margin(egui::Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            egui::RichText::new(title)
                                .size(13.5)
                                .strong()
                                .color(PaletteTheme::TEXT_PRIMARY),
                        );
                        ui.label(
                            egui::RichText::new(subtitle)
                                .size(11.5)
                                .color(PaletteTheme::TEXT_TERTIARY),
                        );
                    });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn_text = if is_recording {
                            "Press keys..."
                        } else {
                            "Record Shortcut"
                        };
                        let clicked = if is_recording {
                            render_accent_button(ui, btn_text).clicked()
                        } else {
                            render_subtle_button(ui, btn_text).clicked()
                        };
                        if clicked {
                            if is_recording {
                                self.recording = None;
                            } else {
                                self.recording = Some(target);
                                self.hotkey_error = None;
                                self.hotkey_status = None;
                            }
                        }

                        if allow_clear && !current_value.trim().is_empty() && !is_recording {
                            ui.add_space(4.0);
                            if render_subtle_button(ui, "Clear").clicked() {
                                self.hotkey_error = None;
                                actions.hotkeys_changed =
                                    Some((config.general.hotkey.clone(), String::new()));
                            }
                        }

                        ui.add_space(8.0);

                        let display = if current_value.trim().is_empty() {
                            "Unassigned"
                        } else {
                            current_value
                        };
                        egui::Frame::NONE
                            .fill(PaletteTheme::CONTROL_SURFACE)
                            .corner_radius(egui::CornerRadius::same(6))
                            .inner_margin(egui::Margin::symmetric(8, 3))
                            .show(ui, |ui| {
                                ui.label(
                                    egui::RichText::new(display)
                                        .size(11.5)
                                        .monospace()
                                        .color(if current_value.trim().is_empty() {
                                            PaletteTheme::TEXT_TERTIARY
                                        } else {
                                            PaletteTheme::TEXT_PRIMARY
                                        }),
                                );
                            });
                    });
                });
            });
    }

    fn render_modules_tab(
        &mut self,
        ui: &mut egui::Ui,
        config: &mut Config,
        modules: &[ModuleStatus],
        actions: &mut SettingsActions,
    ) {
        if modules.is_empty() {
            ui.add_space(16.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    egui::RichText::new("No modules registered.")
                        .size(12.5)
                        .color(PaletteTheme::TEXT_TERTIARY),
                );
            });
            return;
        }

        for status in modules {
            let desc = status.descriptor;
            let mut enabled = status.enabled;
            let mut changed = false;

            egui::Frame::NONE
                .fill(PaletteTheme::CARD_FILL)
                .stroke(egui::Stroke::new(
                    1.0,
                    egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 20),
                ))
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(desc.name)
                                        .size(13.5)
                                        .strong()
                                        .color(PaletteTheme::TEXT_PRIMARY),
                                );
                                if let Some(cmd) = desc.slash_command {
                                    ui.add_space(6.0);
                                    egui::Frame::NONE
                                        .fill(egui::Color32::from_rgba_unmultiplied_const(
                                            200, 16, 46, 42,
                                        ))
                                        .stroke(egui::Stroke::new(
                                            1.0,
                                            egui::Color32::from_rgba_unmultiplied_const(
                                                230, 48, 72, 92,
                                            ),
                                        ))
                                        .corner_radius(egui::CornerRadius::same(5))
                                        .inner_margin(egui::Margin::symmetric(6, 1))
                                        .show(ui, |ui| {
                                            ui.label(
                                                egui::RichText::new(format!("/{cmd}"))
                                                    .size(11.0)
                                                    .monospace()
                                                    .color(PaletteTheme::TEXT_PRIMARY),
                                            );
                                        });
                                }
                            });
                            ui.label(
                                egui::RichText::new(desc.description)
                                    .size(11.5)
                                    .color(PaletteTheme::TEXT_TERTIARY),
                            );
                        });

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if render_toggle_switch(ui, &mut enabled).clicked() {
                                changed = true;
                            }
                        });
                    });

                    // Inline configuration sub-panels for enabled pluggable modules.
                    if status.enabled {
                        match desc.id {
                            "screenshot" => self.render_screenshot_subpanel(ui, config, actions),
                            "color_picker" => {
                                self.render_color_picker_subpanel(ui, config, actions);
                            }
                            "ocr" => self.render_ocr_subpanel(ui, config, actions),
                            "emoji" => self.render_emoji_subpanel(ui, config, actions),
                            "bangs" => self.render_bangs_subpanel(ui, config, actions),
                            "snippets" => self.render_snippets_subpanel(ui, config, actions),
                            _ => {}
                        }
                    }
                });

            if changed {
                actions.module_toggled = Some((desc.id, enabled));
            }

            ui.add_space(8.0);
        }
    }

    fn render_screenshot_subpanel(
        &mut self,
        ui: &mut egui::Ui,
        config: &mut Config,
        actions: &mut SettingsActions,
    ) {
        ui.add_space(10.0);
        ui.painter().hline(
            ui.available_rect_before_wrap().x_range(),
            ui.cursor().top(),
            egui::Stroke::new(1.0, PaletteTheme::SEPARATOR),
        );
        ui.add_space(8.0);

        // 1. Save Folder
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("Save Folder")
                    .size(12.0)
                    .color(PaletteTheme::TEXT_SECONDARY),
            );
            ui.add_space(8.0);
            let field_w = ui.available_width().max(120.0);
            let resp = ui.add_sized(
                [field_w, 26.0],
                egui::TextEdit::singleline(&mut config.screenshot.save_dir)
                    .font(egui::FontId::proportional(12.0))
                    .hint_text(r"Pictures\Darkcast"),
            );
            if resp.changed() {
                actions.screenshot_config_changed = true;
            }
        });

        ui.add_space(8.0);

        // 2. Output Format (PNG / JPG / WebP)
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("Output Format")
                    .size(12.0)
                    .color(PaletteTheme::TEXT_SECONDARY),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                for fmt in ScreenshotFormat::ALL.into_iter().rev() {
                    let selected = config.screenshot.format == fmt;
                    let fill = if selected {
                        egui::Color32::from_rgba_unmultiplied_const(200, 16, 46, 56)
                    } else {
                        PaletteTheme::CONTROL_SURFACE
                    };
                    let stroke = if selected {
                        egui::Stroke::new(
                            1.0,
                            egui::Color32::from_rgba_unmultiplied_const(230, 48, 72, 130),
                        )
                    } else {
                        egui::Stroke::new(
                            1.0,
                            egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 18),
                        )
                    };
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new(fmt.label())
                                    .size(11.5)
                                    .color(if selected {
                                        PaletteTheme::TEXT_PRIMARY
                                    } else {
                                        PaletteTheme::TEXT_SECONDARY
                                    }),
                            )
                            .fill(fill)
                            .stroke(stroke)
                            .corner_radius(egui::CornerRadius::same(6)),
                        )
                        .clicked()
                        && !selected
                    {
                        config.screenshot.format = fmt;
                        actions.screenshot_config_changed = true;
                    }
                    ui.add_space(4.0);
                }
            });
        });

        ui.add_space(8.0);

        // 3. Capture Shortcut
        let mut clear_ss = false;
        let mut toggle_rec_ss = false;
        render_inline_module_hotkey_row(
            ui,
            "Capture Shortcut",
            &config.screenshot.hotkey,
            self.recording == Some(RecordingTarget::Screenshot),
            &self.screenshot_hotkey_error,
            &self.screenshot_hotkey_status,
            &mut toggle_rec_ss,
            &mut clear_ss,
        );
        if toggle_rec_ss {
            self.recording = if self.recording == Some(RecordingTarget::Screenshot) {
                None
            } else {
                Some(RecordingTarget::Screenshot)
            };
            self.screenshot_hotkey_error = None;
            self.screenshot_hotkey_status = None;
        }
        if clear_ss {
            self.screenshot_hotkey_error = None;
            actions.screenshot_hotkey_changed = Some(String::new());
        }
    }

    fn render_color_picker_subpanel(
        &mut self,
        ui: &mut egui::Ui,
        config: &mut Config,
        actions: &mut SettingsActions,
    ) {
        ui.add_space(10.0);
        ui.painter().hline(
            ui.available_rect_before_wrap().x_range(),
            ui.cursor().top(),
            egui::Stroke::new(1.0, PaletteTheme::SEPARATOR),
        );
        ui.add_space(8.0);

        // 1. Output Format (HEX / RGB / HSL)
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("Output Format")
                    .size(12.0)
                    .color(PaletteTheme::TEXT_SECONDARY),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                for fmt in ColorFormat::ALL.into_iter().rev() {
                    let selected = config.color_picker.format == fmt;
                    let fill = if selected {
                        egui::Color32::from_rgba_unmultiplied_const(200, 16, 46, 56)
                    } else {
                        PaletteTheme::CONTROL_SURFACE
                    };
                    let stroke = if selected {
                        egui::Stroke::new(
                            1.0,
                            egui::Color32::from_rgba_unmultiplied_const(230, 48, 72, 130),
                        )
                    } else {
                        egui::Stroke::new(
                            1.0,
                            egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 18),
                        )
                    };
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new(fmt.label())
                                    .size(11.5)
                                    .color(if selected {
                                        PaletteTheme::TEXT_PRIMARY
                                    } else {
                                        PaletteTheme::TEXT_SECONDARY
                                    }),
                            )
                            .fill(fill)
                            .stroke(stroke)
                            .corner_radius(egui::CornerRadius::same(6)),
                        )
                        .clicked()
                        && !selected
                    {
                        config.color_picker.format = fmt;
                        actions.color_picker_config_changed = true;
                    }
                    ui.add_space(4.0);
                }
            });
        });

        ui.add_space(8.0);

        // 2. Color Picker Shortcut
        let mut clear_cp = false;
        let mut toggle_rec_cp = false;
        render_inline_module_hotkey_row(
            ui,
            "Picker Shortcut",
            &config.color_picker.hotkey,
            self.recording == Some(RecordingTarget::ColorPicker),
            &self.color_picker_hotkey_error,
            &self.color_picker_hotkey_status,
            &mut toggle_rec_cp,
            &mut clear_cp,
        );
        if toggle_rec_cp {
            self.recording = if self.recording == Some(RecordingTarget::ColorPicker) {
                None
            } else {
                Some(RecordingTarget::ColorPicker)
            };
            self.color_picker_hotkey_error = None;
            self.color_picker_hotkey_status = None;
        }
        if clear_cp {
            self.color_picker_hotkey_error = None;
            actions.color_picker_hotkey_changed = Some(String::new());
        }
    }

    fn render_ocr_subpanel(
        &mut self,
        ui: &mut egui::Ui,
        config: &mut Config,
        actions: &mut SettingsActions,
    ) {
        ui.add_space(10.0);
        ui.painter().hline(
            ui.available_rect_before_wrap().x_range(),
            ui.cursor().top(),
            egui::Stroke::new(1.0, PaletteTheme::SEPARATOR),
        );
        ui.add_space(8.0);

        let mut clear_ocr = false;
        let mut toggle_rec_ocr = false;
        render_inline_module_hotkey_row(
            ui,
            "OCR Shortcut",
            &config.ocr.hotkey,
            self.recording == Some(RecordingTarget::Ocr),
            &self.ocr_hotkey_error,
            &self.ocr_hotkey_status,
            &mut toggle_rec_ocr,
            &mut clear_ocr,
        );
        if toggle_rec_ocr {
            self.recording = if self.recording == Some(RecordingTarget::Ocr) {
                None
            } else {
                Some(RecordingTarget::Ocr)
            };
            self.ocr_hotkey_error = None;
            self.ocr_hotkey_status = None;
        }
        if clear_ocr {
            self.ocr_hotkey_error = None;
            actions.ocr_hotkey_changed = Some(String::new());
        }
    }

    fn render_emoji_subpanel(
        &mut self,
        ui: &mut egui::Ui,
        config: &mut Config,
        actions: &mut SettingsActions,
    ) {
        ui.add_space(10.0);
        ui.painter().hline(
            ui.available_rect_before_wrap().x_range(),
            ui.cursor().top(),
            egui::Stroke::new(1.0, PaletteTheme::SEPARATOR),
        );
        ui.add_space(8.0);

        // 1. Auto-paste on Enter toggle
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("Auto-paste on Enter")
                    .size(12.0)
                    .color(PaletteTheme::TEXT_SECONDARY),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if render_toggle_switch(ui, &mut config.emoji.auto_paste).clicked() {
                    actions.emoji_config_changed = true;
                }
            });
        });

        ui.add_space(8.0);

        // 2. Emoji Shortcut
        let mut clear_emoji = false;
        let mut toggle_rec_emoji = false;
        render_inline_module_hotkey_row(
            ui,
            "Emoji Shortcut",
            &config.emoji.hotkey,
            self.recording == Some(RecordingTarget::Emoji),
            &self.emoji_hotkey_error,
            &self.emoji_hotkey_status,
            &mut toggle_rec_emoji,
            &mut clear_emoji,
        );
        if toggle_rec_emoji {
            self.recording = if self.recording == Some(RecordingTarget::Emoji) {
                None
            } else {
                Some(RecordingTarget::Emoji)
            };
            self.emoji_hotkey_error = None;
            self.emoji_hotkey_status = None;
        }
        if clear_emoji {
            self.emoji_hotkey_error = None;
            actions.emoji_hotkey_changed = Some(String::new());
        }
    }

    fn render_bangs_subpanel(
        &mut self,
        ui: &mut egui::Ui,
        config: &mut Config,
        actions: &mut SettingsActions,
    ) {
        ui.add_space(10.0);
        ui.painter().hline(
            ui.available_rect_before_wrap().x_range(),
            ui.cursor().top(),
            egui::Stroke::new(1.0, PaletteTheme::SEPARATOR),
        );
        ui.add_space(8.0);

        // Add custom bang form
        let mut submit = false;
        ui.horizontal(|ui| {
            let trig_resp = ui.add_sized(
                [76.0, 26.0],
                egui::TextEdit::singleline(&mut self.draft_bang_trigger)
                    .font(egui::FontId::monospace(12.0))
                    .hint_text("!crates"),
            );
            ui.add_space(6.0);
            let url_w = (ui.available_width() - 62.0).max(120.0);
            let url_resp = ui.add_sized(
                [url_w, 26.0],
                egui::TextEdit::singleline(&mut self.draft_bang_url)
                    .font(egui::FontId::proportional(11.5))
                    .hint_text("https://crates.io/search?q={query}"),
            );
            if (trig_resp.lost_focus() || url_resp.lost_focus())
                && ui.input(|i| i.key_pressed(egui::Key::Enter))
            {
                submit = true;
            }
            ui.add_space(4.0);
            if ui
                .add_sized(
                    [52.0, 26.0],
                    egui::Button::new(
                        egui::RichText::new("Add")
                            .size(11.5)
                            .color(PaletteTheme::TEXT_PRIMARY),
                    )
                    .fill(egui::Color32::from_rgba_unmultiplied_const(200, 16, 46, 56))
                    .stroke(egui::Stroke::new(
                        1.0,
                        egui::Color32::from_rgba_unmultiplied_const(230, 48, 72, 110),
                    ))
                    .corner_radius(egui::CornerRadius::same(6)),
                )
                .clicked()
            {
                submit = true;
            }
        });

        if submit {
            let trig = self
                .draft_bang_trigger
                .trim()
                .trim_start_matches('!')
                .to_ascii_lowercase();
            let url = self.draft_bang_url.trim().to_string();
            if trig.is_empty() || trig.contains(char::is_whitespace) {
                self.bang_error = Some("Enter a short trigger without spaces (e.g. !crates).".to_string());
            } else if !url.starts_with("http://") && !url.starts_with("https://") {
                self.bang_error = Some("URL template must start with http:// or https://".to_string());
            } else {
                config.bangs.entries.insert(trig, url);
                self.draft_bang_trigger.clear();
                self.draft_bang_url.clear();
                self.bang_error = None;
                actions.bangs_config_changed = true;
            }
        }

        if let Some(err) = &self.bang_error {
            ui.add_space(4.0);
            render_error_banner(ui, err);
        }

        ui.add_space(6.0);

        let mut remove_key: Option<String> = None;
        for (trig, url) in &config.bangs.entries {
            ui.horizontal(|ui| {
                egui::Frame::NONE
                    .fill(PaletteTheme::CONTROL_SURFACE)
                    .corner_radius(egui::CornerRadius::same(5))
                    .inner_margin(egui::Margin::symmetric(6, 1))
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(format!("!{trig}"))
                                .size(11.5)
                                .monospace()
                                .color(PaletteTheme::TEXT_PRIMARY),
                        );
                    });
                ui.add_space(6.0);
                let display_url: String = if url.chars().count() > 46 {
                    format!("{}…", url.chars().take(46).collect::<String>())
                } else {
                    url.clone()
                };
                ui.label(
                    egui::RichText::new(display_url)
                        .size(11.0)
                        .color(PaletteTheme::TEXT_TERTIARY),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new("Remove")
                                    .size(11.0)
                                    .color(PaletteTheme::TEXT_TERTIARY),
                            )
                            .fill(egui::Color32::TRANSPARENT)
                            .stroke(egui::Stroke::NONE),
                        )
                        .clicked()
                    {
                        remove_key = Some(trig.clone());
                    }
                });
            });
            ui.add_space(2.0);
        }

        if let Some(key) = remove_key {
            config.bangs.entries.remove(&key);
            actions.bangs_config_changed = true;
        }
    }

    fn render_snippets_subpanel(
        &mut self,
        ui: &mut egui::Ui,
        config: &mut Config,
        actions: &mut SettingsActions,
    ) {
        ui.add_space(10.0);
        ui.painter().hline(
            ui.available_rect_before_wrap().x_range(),
            ui.cursor().top(),
            egui::Stroke::new(1.0, PaletteTheme::SEPARATOR),
        );
        ui.add_space(8.0);

        // Name + Keyword row
        ui.horizontal(|ui| {
            let half_w = ((ui.available_width() - 8.0) * 0.58).max(100.0);
            let kw_w = (ui.available_width() - half_w - 8.0).max(70.0);
            ui.add_sized(
                [half_w, 26.0],
                egui::TextEdit::singleline(&mut self.draft_snip_name)
                    .font(egui::FontId::proportional(12.0))
                    .hint_text("Snippet name (e.g. Deploy Command)"),
            );
            ui.add_space(6.0);
            ui.add_sized(
                [kw_w, 26.0],
                egui::TextEdit::singleline(&mut self.draft_snip_keyword)
                    .font(egui::FontId::monospace(12.0))
                    .hint_text("Keyword (optional)"),
            );
        });

        ui.add_space(6.0);

        // Multi-line content input
        let full_w = ui.available_width().max(160.0);
        ui.add_sized(
            [full_w, 56.0],
            egui::TextEdit::multiline(&mut self.draft_snip_content)
                .desired_rows(3)
                .font(egui::FontId::monospace(11.5))
                .hint_text("Reusable text block, template, or command..."),
        );

        ui.add_space(6.0);

        ui.horizontal(|ui| {
            if let Some(err) = &self.snippet_error {
                ui.label(
                    egui::RichText::new(err)
                        .size(11.0)
                        .color(PaletteTheme::ACCENT),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new("Add Snippet")
                                .size(11.5)
                                .color(PaletteTheme::TEXT_PRIMARY),
                        )
                        .fill(egui::Color32::from_rgba_unmultiplied_const(200, 16, 46, 56))
                        .stroke(egui::Stroke::new(
                            1.0,
                            egui::Color32::from_rgba_unmultiplied_const(230, 48, 72, 110),
                        ))
                        .corner_radius(egui::CornerRadius::same(6)),
                    )
                    .clicked()
                {
                    let name = self.draft_snip_name.trim().to_string();
                    let keyword = self.draft_snip_keyword.trim().to_string();
                    let content = self.draft_snip_content.clone();
                    if name.is_empty() {
                        self.snippet_error = Some("Snippet name cannot be empty.".to_string());
                    } else if content.trim().is_empty() {
                        self.snippet_error = Some("Snippet content cannot be empty.".to_string());
                    } else {
                        config.snippets.push(SnippetEntry {
                            name,
                            keyword,
                            content,
                        });
                        self.draft_snip_name.clear();
                        self.draft_snip_keyword.clear();
                        self.draft_snip_content.clear();
                        self.snippet_error = None;
                        actions.snippets_config_changed = true;
                    }
                }
            });
        });

        if !config.snippets.is_empty() {
            ui.add_space(6.0);
            let mut remove_idx: Option<usize> = None;
            for (idx, snip) in config.snippets.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(&snip.name)
                            .size(12.0)
                            .strong()
                            .color(PaletteTheme::TEXT_PRIMARY),
                    );
                    if !snip.keyword.trim().is_empty() {
                        ui.add_space(4.0);
                        egui::Frame::NONE
                            .fill(PaletteTheme::CONTROL_SURFACE)
                            .corner_radius(egui::CornerRadius::same(4))
                            .inner_margin(egui::Margin::symmetric(5, 1))
                            .show(ui, |ui| {
                                ui.label(
                                    egui::RichText::new(snip.keyword.trim())
                                        .size(10.5)
                                        .monospace()
                                        .color(PaletteTheme::TEXT_SECONDARY),
                                );
                            });
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("Delete")
                                        .size(11.0)
                                        .color(PaletteTheme::TEXT_TERTIARY),
                                )
                                .fill(egui::Color32::TRANSPARENT)
                                .stroke(egui::Stroke::NONE),
                            )
                            .clicked()
                        {
                            remove_idx = Some(idx);
                        }
                    });
                });
                ui.add_space(2.0);
            }
            if let Some(idx) = remove_idx {
                config.snippets.remove(idx);
                actions.snippets_config_changed = true;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_inline_module_hotkey_row(
    ui: &mut egui::Ui,
    label: &str,
    current_hotkey: &str,
    is_recording: bool,
    error: &Option<String>,
    status: &Option<String>,
    out_toggle_record: &mut bool,
    out_clear: &mut bool,
) {
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(label)
                .size(12.0)
                .color(PaletteTheme::TEXT_SECONDARY),
        );

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let rec_label = if is_recording {
                "Press keys..."
            } else {
                "Record Shortcut"
            };
            if ui
                .add(
                    egui::Button::new(
                        egui::RichText::new(rec_label)
                            .size(11.5)
                            .color(PaletteTheme::TEXT_PRIMARY),
                    )
                    .fill(if is_recording {
                        egui::Color32::from_rgba_unmultiplied_const(200, 16, 46, 56)
                    } else {
                        PaletteTheme::CONTROL_SURFACE
                    })
                    .stroke(egui::Stroke::new(
                        1.0,
                        if is_recording {
                            PaletteTheme::ACCENT
                        } else {
                            egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 22)
                        },
                    ))
                    .corner_radius(egui::CornerRadius::same(7)),
                )
                .clicked()
            {
                *out_toggle_record = true;
            }

            if !current_hotkey.trim().is_empty() && !is_recording {
                ui.add_space(4.0);
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new("Clear")
                                .size(11.0)
                                .color(PaletteTheme::TEXT_TERTIARY),
                        )
                        .fill(egui::Color32::TRANSPARENT)
                        .stroke(egui::Stroke::NONE),
                    )
                    .clicked()
                {
                    *out_clear = true;
                }
            }

            ui.add_space(8.0);
            let display = if current_hotkey.trim().is_empty() {
                "Unassigned"
            } else {
                current_hotkey
            };
            egui::Frame::NONE
                .fill(PaletteTheme::CONTROL_SURFACE)
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(8, 3))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(display)
                            .size(11.5)
                            .monospace()
                            .color(if current_hotkey.trim().is_empty() {
                                PaletteTheme::TEXT_TERTIARY
                            } else {
                                PaletteTheme::TEXT_PRIMARY
                            }),
                    );
                });
        });
    });

    if let Some(err) = error {
        ui.add_space(6.0);
        render_error_banner(ui, err);
    } else if let Some(msg) = status {
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(msg)
                .size(11.5)
                .color(PaletteTheme::TEXT_SECONDARY),
        );
    }
}

fn render_tab_pill(ui: &mut egui::Ui, label: &str, selected: bool) -> egui::Response {
    let fill = if selected {
        PaletteTheme::ROW_SELECTED
    } else {
        egui::Color32::TRANSPARENT
    };
    let stroke = if selected {
        egui::Stroke::new(1.0, PaletteTheme::ROW_SELECTED_STROKE)
    } else {
        egui::Stroke::NONE
    };
    let text_col = if selected {
        PaletteTheme::TEXT_PRIMARY
    } else {
        PaletteTheme::TEXT_SECONDARY
    };

    ui.add(
        egui::Button::new(egui::RichText::new(label).size(12.5).color(text_col))
            .fill(fill)
            .stroke(stroke)
            .corner_radius(egui::CornerRadius::same(8)),
    )
}

fn render_setting_toggle_row(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    value: &mut bool,
) -> bool {
    let mut changed = false;
    egui::Frame::NONE
        .fill(PaletteTheme::CARD_FILL)
        .stroke(egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 20),
        ))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        egui::RichText::new(title)
                            .size(13.5)
                            .strong()
                            .color(PaletteTheme::TEXT_PRIMARY),
                    );
                    ui.label(
                        egui::RichText::new(subtitle)
                            .size(11.5)
                            .color(PaletteTheme::TEXT_TERTIARY),
                    );
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if render_toggle_switch(ui, value).clicked() {
                        changed = true;
                    }
                });
            });
        });
    changed
}

fn render_toggle_switch(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let desired = egui::vec2(38.0, 21.0);
    let (rect, mut resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }

    let track_fill = if *on {
        egui::Color32::from_rgb(200, 16, 46)
    } else {
        egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 28)
    };
    let track_stroke = if *on {
        egui::Color32::from_rgb(230, 48, 72)
    } else {
        egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 42)
    };

    ui.painter().rect(
        rect,
        egui::CornerRadius::same(11),
        track_fill,
        egui::Stroke::new(1.0, track_stroke),
        egui::StrokeKind::Inside,
    );

    let knob_r = 7.5;
    let knob_x = if *on {
        rect.right() - knob_r - 3.0
    } else {
        rect.left() + knob_r + 3.0
    };
    ui.painter().circle_filled(
        egui::pos2(knob_x, rect.center().y),
        knob_r,
        egui::Color32::from_rgb(248, 249, 252),
    );

    resp
}

fn render_input_box(
    ui: &mut egui::Ui,
    salt: &str,
    value: &mut String,
    hint: &str,
    total_width: f32,
) -> egui::Response {
    let inner_w = (total_width - 18.0).max(40.0);
    let id = egui::Id::unique(salt);
    let is_focused = ui.memory(|m| m.has_focus(id));
    let stroke_col = if is_focused {
        egui::Color32::from_rgb(230, 48, 72)
    } else {
        egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 30)
    };

    let frame = egui::Frame::NONE
        .fill(egui::Color32::from_rgba_unmultiplied_const(8, 8, 12, 215))
        .stroke(egui::Stroke::new(1.0, stroke_col))
        .corner_radius(egui::CornerRadius::same(7))
        .inner_margin(egui::Margin::symmetric(8, 5));

    frame
        .show(ui, |ui| {
            ui.set_width(inner_w);
            ui.add_sized(
                [inner_w, 20.0],
                egui::TextEdit::singleline(value)
                    .id(id)
                    .frame(egui::Frame::NONE)
                    .margin(egui::vec2(0.0, 0.0))
                    .align(egui::Align2::LEFT_CENTER)
                    .desired_width(inner_w)
                    .font(egui::FontId::proportional(12.5))
                    .text_color(PaletteTheme::TEXT_PRIMARY)
                    .hint_text(egui::RichText::new(hint).color(PaletteTheme::TEXT_TERTIARY)),
            )
        })
        .inner
}

fn render_accent_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(
            egui::RichText::new(label)
                .size(12.0)
                .strong()
                .color(egui::Color32::WHITE),
        )
        .fill(egui::Color32::from_rgb(200, 16, 46))
        .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(230, 48, 72)))
        .corner_radius(egui::CornerRadius::same(7)),
    )
}

fn render_subtle_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(
            egui::RichText::new(label)
                .size(11.5)
                .color(PaletteTheme::TEXT_SECONDARY),
        )
        .fill(PaletteTheme::CONTROL_SURFACE)
        .stroke(egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 22),
        ))
        .corner_radius(egui::CornerRadius::same(7)),
    )
}

fn render_error_banner(ui: &mut egui::Ui, message: &str) {
    egui::Frame::NONE
        .fill(egui::Color32::from_rgba_unmultiplied_const(220, 38, 38, 32))
        .stroke(egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied_const(248, 113, 113, 100),
        ))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(message)
                    .size(12.0)
                    .color(egui::Color32::from_rgb(252, 165, 165)),
            );
        });
}
