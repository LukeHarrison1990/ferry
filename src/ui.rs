//! The Ferry window.

use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, Margin, RichText, Stroke, TextStyle, Vec2};
use ferry::config::{self, FtpsMode, Settings};
use ferry::engine::Engine;
use ferry::netif::{self, Adapter};
use ferry::state::{Level, Shared, human_bytes};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const ACCENT: Color32 = Color32::from_rgb(0x1E, 0x6F, 0xD9);
const TEAL: Color32 = Color32::from_rgb(0x0F, 0xB5, 0xA6);
const GO: Color32 = Color32::from_rgb(0x16, 0xA3, 0x4A);
const STOP: Color32 = Color32::from_rgb(0xDC, 0x26, 0x26);
const WARN: Color32 = Color32::from_rgb(0xD9, 0x77, 0x06);

pub struct FerryApp {
    settings: Settings,
    saved: Settings,
    last_save: Instant,
    engine: Option<Engine>,
    shared: Shared,
    adapters: Vec<Adapter>,
    password_input: String,
    show_password: bool,
    error: Option<String>,
    toast: Option<(String, Instant)>,
    log_filter: String,
    logo: Option<egui::TextureHandle>,
    first_frame: bool,
}

impl FerryApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_fonts(&cc.egui_ctx);
        setup_style(&cc.egui_ctx);

        let shared = Shared::new();
        let ctx = cc.egui_ctx.clone();
        shared.set_notifier(move || ctx.request_repaint());

        let logo = image::load_from_memory(include_bytes!("../assets/icon.png")).ok().map(|img| {
            let img = img.to_rgba8();
            let size = [img.width() as usize, img.height() as usize];
            cc.egui_ctx.load_texture("logo", egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()), egui::TextureOptions::LINEAR)
        });

        let (engine, error) = match Engine::new(shared.clone()) {
            Ok(e) => (Some(e), None),
            Err(e) => (None, Some(format!("Ferry couldn't start its network engine: {e}"))),
        };

        let settings = config::load();
        let mut app = FerryApp {
            saved: settings.clone(),
            settings,
            last_save: Instant::now(),
            engine,
            shared,
            adapters: netif::list(),
            password_input: String::new(),
            show_password: false,
            error,
            toast: None,
            log_filter: String::new(),
            logo,
            first_frame: true,
        };
        app.check_adapter_still_exists();
        app.shared.info(format!(
            "Ferry {} ready. Settings are kept in {}",
            ferry::APP_VERSION,
            config::data_dir().display()
        ));
        app
    }

    fn running(&self) -> bool {
        self.engine.as_ref().is_some_and(|e| e.is_running())
    }

    fn check_adapter_still_exists(&mut self) {
        if !self.adapters.iter().any(|a| a.ip.to_string() == self.settings.bind_ip) {
            if self.settings.bind_ip != "0.0.0.0" {
                self.shared.warn(format!(
                    "The saved network adapter ({}) isn't available, so Ferry will listen on all adapters.",
                    self.settings.bind_ip
                ));
            }
            self.settings.bind_ip = "0.0.0.0".into();
        }
    }

    fn commit_password(&mut self) {
        if !self.password_input.is_empty() {
            self.settings.set_password(&self.password_input);
            self.password_input.clear();
        }
    }

    fn save_now(&mut self) {
        self.commit_password();
        if self.settings != self.saved {
            match config::save(&self.settings) {
                Ok(()) => self.saved = self.settings.clone(),
                Err(e) => self.error = Some(format!("Couldn't save settings: {e}")),
            }
        }
        self.last_save = Instant::now();
    }

    fn start(&mut self) {
        self.save_now();
        self.error = None;
        let Some(engine) = self.engine.as_mut() else { return };
        if let Err(e) = engine.start(&self.settings) {
            self.shared.error(e.clone());
            self.error = Some(e);
        }
    }

    fn stop(&mut self) {
        if let Some(e) = self.engine.as_mut() {
            e.stop();
        }
    }

    fn toast(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now()));
    }

    fn copy(&mut self, ctx: &egui::Context, text: String) {
        ctx.copy_text(text);
        self.toast("Copied to the clipboard");
    }
}

impl eframe::App for FerryApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(e) = self.engine.as_mut() {
            e.check_health();
        }
        if self.first_frame {
            self.first_frame = false;
            if self.settings.autostart {
                self.shared.info("Starting automatically, as set in Advanced settings.");
                self.start();
            }
        }
        if self.settings != self.saved && self.last_save.elapsed() > Duration::from_secs(1) {
            self.save_now();
        }
        if self.running() {
            // Keep the "connected for" times ticking.
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            self.save_now();
            self.stop();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.header(ui);
        self.status_bar(ui);
        egui::Panel::left("settings")
            .resizable(false)
            .exact_size(392.0)
            .frame(egui::Frame::new().fill(ui.visuals().panel_fill).inner_margin(Margin::symmetric(14, 10)))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| self.settings_panel(ui));
            });
        egui::CentralPanel::default_margins().show(ui, |ui| self.main_panel(ui, &ctx));
        self.toast_overlay(&ctx);
    }
}

// ---------------------------------------------------------------------------------------------
// Header and status bar
// ---------------------------------------------------------------------------------------------

impl FerryApp {
    fn header(&mut self, ui: &mut egui::Ui) {
        let running = self.running();
        let frame = egui::Frame::new().fill(ui.visuals().extreme_bg_color).inner_margin(Margin::symmetric(16, 10));
        egui::Panel::top("header").frame(frame).show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(logo) = &self.logo {
                    ui.add(egui::Image::new(logo).fit_to_exact_size(Vec2::splat(40.0)));
                }
                ui.vertical(|ui| {
                    ui.label(RichText::new("Ferry").size(22.0).strong());
                    ui.label(RichText::new("Portable FTP, FTPS & SFTP server").weak());
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (text, fill) = if running { ("⏹  Stop server", STOP) } else { ("▶  Start server", GO) };
                    let button = egui::Button::new(RichText::new(text).size(16.0).strong().color(Color32::WHITE))
                        .fill(fill)
                        .min_size(Vec2::new(170.0, 40.0))
                        .corner_radius(CornerRadius::same(8));
                    let enabled = self.engine.is_some();
                    if ui.add_enabled(enabled, button).clicked() {
                        if running { self.stop() } else { self.start() }
                    }
                    ui.add_space(12.0);
                    let (dot, label) = if running { (GO, "Running") } else { (Color32::GRAY, "Stopped") };
                    egui::Frame::new()
                        .fill(dot.gamma_multiply(0.15))
                        .corner_radius(CornerRadius::same(12))
                        .inner_margin(Margin::symmetric(10, 4))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                                ui.painter().circle_filled(rect.center(), 5.0, dot);
                                ui.label(RichText::new(label).color(dot).strong());
                            });
                        });
                });
            });
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let (down, up, logins, connected) = {
            let g = self.shared.lock();
            (g.total_downloaded, g.total_uploaded, g.total_logins, g.sessions.len())
        };
        egui::Panel::bottom("status").frame(egui::Frame::new().inner_margin(Margin::symmetric(12, 5)).fill(ui.visuals().extreme_bg_color)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("Settings: {}", config::settings_path().display())).weak().small());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(format!("v{}", ferry::APP_VERSION)).weak().small());
                    ui.separator();
                    ui.label(RichText::new(format!(
                        "{connected} connected  ·  {logins} logins  ·  ⬇ {}  ⬆ {}",
                        human_bytes(down),
                        human_bytes(up)
                    ))
                    .small());
                });
            });
        });
    }

    fn toast_overlay(&mut self, ctx: &egui::Context) {
        if let Some((text, when)) = &self.toast {
            if when.elapsed() > Duration::from_millis(1800) {
                self.toast = None;
                return;
            }
            ctx.request_repaint_after(Duration::from_millis(100));
            egui::Area::new(egui::Id::unique("toast"))
                .anchor(egui::Align2::CENTER_BOTTOM, Vec2::new(0.0, -48.0))
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(Color32::from_black_alpha(220))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(14, 8))
                        .show(ui, |ui| ui.label(RichText::new(text.as_str()).color(Color32::WHITE)));
                });
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Settings panel
// ---------------------------------------------------------------------------------------------

fn section(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(6.0);
    egui::Frame::group(ui.style())
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).strong().size(15.0).color(ui.visuals().strong_text_color()));
            ui.add_space(4.0);
            add(ui);
        });
}

fn port_field(ui: &mut egui::Ui, port: &mut u16) -> egui::Response {
    ui.add(egui::DragValue::new(port).range(1..=65535).speed(0.0))
}

impl FerryApp {
    fn settings_panel(&mut self, ui: &mut egui::Ui) {
        let running = self.running();
        if running {
            egui::Frame::new()
                .fill(ACCENT.gamma_multiply(0.15))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label("Stop the server to change these settings.");
                });
        }
        ui.add_enabled_ui(!running, |ui| {
            self.folder_section(ui);
            self.network_section(ui);
            self.protocol_section(ui);
            self.login_section(ui);
            self.permission_section(ui);
            self.advanced_section(ui);
        });
        ui.add_space(8.0);
    }

    fn folder_section(&mut self, ui: &mut egui::Ui) {
        section(ui, "📁  Shared folder", |ui| {
            let mut text = self.settings.root.display().to_string();
            let resp = ui.add(egui::TextEdit::singleline(&mut text).desired_width(f32::INFINITY).hint_text("Choose a folder to share"));
            if resp.changed() {
                self.settings.root = PathBuf::from(text);
            }
            ui.horizontal(|ui| {
                if ui.button("Browse…").clicked() {
                    let mut dialog = rfd::FileDialog::new().set_title("Choose the folder to share");
                    if self.settings.root.is_dir() {
                        dialog = dialog.set_directory(&self.settings.root);
                    }
                    if let Some(folder) = dialog.pick_folder() {
                        self.settings.root = folder;
                    }
                }
                if ui.add_enabled(self.settings.root.is_dir(), egui::Button::new("Open")).clicked() {
                    open_in_file_manager(&self.settings.root);
                }
                if !self.settings.root.is_dir() {
                    ui.label(RichText::new("Folder not found").color(STOP));
                }
            });
        });
    }

    fn network_section(&mut self, ui: &mut egui::Ui) {
        section(ui, "🖧  Network adapter", |ui| {
            let current = self
                .adapters
                .iter()
                .find(|a| a.ip.to_string() == self.settings.bind_ip)
                .map(|a| a.label())
                .unwrap_or_else(|| self.settings.bind_ip.clone());
            ui.horizontal(|ui| {
                let width = ui.available_width() - 40.0;
                egui::ComboBox::from_id_salt("adapter").width(width).selected_text(current).show_ui(ui, |ui| {
                    for a in &self.adapters {
                        ui.selectable_value(&mut self.settings.bind_ip, a.ip.to_string(), a.label());
                    }
                });
                if ui.button("🔄").on_hover_text("Refresh the list of adapters").clicked() {
                    self.adapters = netif::list();
                    self.check_adapter_still_exists();
                }
            });
            ui.label(
                RichText::new("Choose one adapter to serve only that network (for example a cable to a device), or all of them.")
                    .weak()
                    .small(),
            );
        });
    }

    fn protocol_section(&mut self, ui: &mut egui::Ui) {
        section(ui, "🔌  Protocols", |ui| {
            egui::Grid::new("protocols").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                ui.checkbox(&mut self.settings.ftp_enabled, "FTP");
                ui.horizontal(|ui| {
                    ui.label("Port");
                    port_field(ui, &mut self.settings.ftp_port);
                });
                ui.end_row();

                ui.label("    FTPS");
                ui.add_enabled_ui(self.settings.ftp_enabled, |ui| {
                    egui::ComboBox::from_id_salt("ftps").selected_text(self.settings.ftps.label()).show_ui(ui, |ui| {
                        for m in FtpsMode::ALL {
                            ui.selectable_value(&mut self.settings.ftps, m, m.label());
                        }
                    });
                });
                ui.end_row();

                ui.checkbox(&mut self.settings.sftp_enabled, "SFTP");
                ui.horizontal(|ui| {
                    ui.label("Port");
                    port_field(ui, &mut self.settings.sftp_port);
                });
                ui.end_row();
            });
            if self.settings.ftp_enabled && self.settings.ftps == FtpsMode::Required {
                ui.label(RichText::new("Plain FTP clients (and most network devices) won't be able to connect.").color(WARN).small());
            }
        });
    }

    fn login_section(&mut self, ui: &mut egui::Ui) {
        section(ui, "👤  Logins", |ui| {
            ui.checkbox(&mut self.settings.allow_anonymous, "Allow anonymous logins")
                .on_hover_text("Anyone can log in with the username \"anonymous\" (or \"ftp\") and any password, or none.");
            ui.indent("anon", |ui| {
                ui.add_enabled_ui(self.settings.allow_anonymous, |ui| {
                    ui.checkbox(&mut self.settings.anonymous_read_only, "Anonymous users can only download");
                });
            });
            ui.add_space(4.0);
            ui.checkbox(&mut self.settings.account_enabled, "User account with a password");
            ui.add_enabled_ui(self.settings.account_enabled, |ui| {
                egui::Grid::new("account").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                    ui.label("Username");
                    ui.add(egui::TextEdit::singleline(&mut self.settings.username).desired_width(200.0));
                    ui.end_row();
                    ui.label("Password");
                    ui.horizontal(|ui| {
                        let hint = if self.settings.password_hash.is_empty() { "Choose a password" } else { "Saved (type to change)" };
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.password_input)
                                .password(!self.show_password)
                                .hint_text(hint)
                                .desired_width(170.0),
                        );
                        if resp.lost_focus() {
                            self.commit_password();
                        }
                        if ui.selectable_label(self.show_password, "👁").on_hover_text("Show what you're typing").clicked() {
                            self.show_password = !self.show_password;
                        }
                    });
                    ui.end_row();
                });
                if !self.settings.password_hash.is_empty() && self.password_input.is_empty() {
                    ui.label(RichText::new("The password is stored as a secure hash, never as plain text.").weak().small());
                }
            });
            if !self.settings.allow_anonymous && !self.settings.account_enabled {
                ui.label(RichText::new("Turn on at least one way to log in.").color(STOP).small());
            }
        });
    }

    fn permission_section(&mut self, ui: &mut egui::Ui) {
        section(ui, "🔒  Permissions", |ui| {
            let p = &mut self.settings.permissions;
            egui::Grid::new("perms").num_columns(2).spacing([24.0, 6.0]).show(ui, |ui| {
                ui.checkbox(&mut p.download, "Download");
                ui.checkbox(&mut p.upload, "Upload new files");
                ui.end_row();
                ui.checkbox(&mut p.modify, "Delete, rename & overwrite");
                ui.checkbox(&mut p.make_dirs, "Create folders");
                ui.end_row();
            });
            ui.horizontal(|ui| {
                if ui.small_button("Full access").clicked() {
                    *p = config::Permissions::FULL;
                }
                if ui.small_button("Read only").clicked() {
                    *p = config::Permissions::READ_ONLY;
                }
            });
        });
    }

    fn advanced_section(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        egui::CollapsingHeader::new(RichText::new("⚙  Advanced").strong().size(15.0)).default_open(false).show(ui, |ui| {
            let s = &mut self.settings;
            egui::Grid::new("advanced").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                ui.label("Passive ports").on_hover_text("The range of ports FTP uses for file transfers in passive mode. Open these in your firewall if needed.");
                ui.horizontal(|ui| {
                    port_field(ui, &mut s.passive_port_start);
                    ui.label("to");
                    port_field(ui, &mut s.passive_port_end);
                });
                ui.end_row();

                ui.label("Passive address").on_hover_text("Leave blank normally. If people connect from the internet through a router, enter your public IP address.");
                ui.add(egui::TextEdit::singleline(&mut s.passive_ip).hint_text("Automatic").desired_width(150.0));
                ui.end_row();

                ui.label("Idle timeout");
                ui.add(egui::DragValue::new(&mut s.idle_timeout_secs).range(30..=86400).suffix(" s").speed(5.0));
                ui.end_row();
            });
            ui.checkbox(&mut s.allow_active_mode, "Allow active mode FTP (needed by some older devices)");
            ui.checkbox(&mut s.block_failed_logins, "Slow down repeated failed logins");
            ui.checkbox(&mut s.autostart, "Start the server when Ferry opens");
            ui.checkbox(&mut s.log_to_file, "Save the activity log to a file");
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("Open data folder").clicked() {
                    open_in_file_manager(&config::data_dir());
                }
                if ui.button("New FTPS certificate").on_hover_text("Replace the self-signed certificate used for FTPS").clicked() {
                    match ferry::keys::regenerate_certificate(&config::data_dir()) {
                        Ok(t) => {
                            self.shared.success(format!("Made a new FTPS certificate. SHA-256: {}", t.fingerprint));
                            self.toast = Some(("New certificate made".into(), Instant::now()));
                        }
                        Err(e) => self.shared.error(format!("Couldn't make a new certificate: {e}")),
                    }
                }
                if ui.button("Reset settings").clicked() {
                    let keep_root = self.settings.root.clone();
                    self.settings = Settings { root: keep_root, ..Settings::default() };
                    self.password_input.clear();
                }
            });
        });
    }
}

// ---------------------------------------------------------------------------------------------
// Main panel: how to connect, sessions and log
// ---------------------------------------------------------------------------------------------

fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::group(ui.style()).corner_radius(CornerRadius::same(10)).inner_margin(Margin::same(12)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui);
    });
}

impl FerryApp {
    fn main_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if let Some(err) = self.error.clone() {
            egui::Frame::new()
                .fill(STOP.gamma_multiply(0.18))
                .stroke(Stroke::new(1.0, STOP))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("⚠").color(STOP).size(18.0));
                        ui.add(egui::Label::new(RichText::new(err)).wrap());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("✖").on_hover_text("Dismiss").clicked() {
                                self.error = None;
                            }
                        });
                    });
                });
            ui.add_space(8.0);
        }

        self.connect_card(ui, ctx);
        ui.add_space(8.0);
        self.sessions_card(ui);
        ui.add_space(8.0);
        self.log_card(ui, ctx);
    }

    fn connect_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let info = self.engine.as_ref().and_then(|e| e.info()).cloned();
        card(ui, |ui| {
            ui.label(RichText::new("How to connect").strong().size(15.0));
            ui.add_space(4.0);
            let Some(info) = info else {
                ui.label(format!("Press Start server to share \"{}\".", self.settings.root.display()));
                ui.label(
                    RichText::new("Windows may ask whether to allow Ferry through the firewall the first time. Allow it on the networks you want to share with.")
                        .weak()
                        .small(),
                );
                return;
            };
            let mut to_copy: Option<String> = None;
            egui::Grid::new("addresses").num_columns(3).spacing([12.0, 6.0]).show(ui, |ui| {
                for (kind, list) in [("FTP", &info.ftp_addresses), ("SFTP", &info.sftp_addresses)] {
                    for (i, addr) in list.iter().enumerate() {
                        ui.label(if i == 0 { RichText::new(kind).strong() } else { RichText::new("") });
                        ui.label(RichText::new(addr).monospace().color(ACCENT));
                        if ui.small_button("📋 Copy").clicked() {
                            to_copy = Some(addr.clone());
                        }
                        ui.end_row();
                    }
                }
                let s = &info.settings;
                ui.label(RichText::new("Login").strong());
                let mut ways = Vec::new();
                if s.allow_anonymous {
                    ways.push("username anonymous, any password".to_string());
                }
                if s.account_enabled {
                    ways.push(format!("username {} with its password", s.username.trim()));
                }
                ui.add(egui::Label::new(ways.join(", or ")).wrap());
                ui.end_row();
                if let Some(fp) = &info.sftp_fingerprint {
                    ui.label(RichText::new("SFTP key").strong()).on_hover_text("Clients show this the first time they connect. Check it matches.");
                    ui.label(RichText::new(fp).monospace().small());
                    if ui.small_button("📋 Copy").clicked() {
                        to_copy = Some(fp.clone());
                    }
                    ui.end_row();
                }
                if let Some(fp) = &info.ftps_fingerprint {
                    ui.label(RichText::new("FTPS cert").strong()).on_hover_text("SHA-256 fingerprint of Ferry's self-signed certificate.");
                    let short: String = fp.chars().take(47).collect();
                    ui.label(RichText::new(format!("{short}…")).monospace().small()).on_hover_text(fp);
                    if ui.small_button("📋 Copy").clicked() {
                        to_copy = Some(fp.clone());
                    }
                    ui.end_row();
                }
            });
            if let Some(text) = to_copy {
                self.copy(ctx, text);
            }
        });
    }

    fn sessions_card(&mut self, ui: &mut egui::Ui) {
        let sessions: Vec<_> = self.shared.lock().sessions.values().cloned().collect();
        card(ui, |ui| {
            ui.label(RichText::new(format!("Connected ({})", sessions.len())).strong().size(15.0));
            ui.add_space(4.0);
            if sessions.is_empty() {
                ui.label(RichText::new("No one is connected.").weak());
                return;
            }
            egui::ScrollArea::both().id_salt("sessions").max_height(150.0).auto_shrink([false, true]).show(ui, |ui| {
                egui::Grid::new("sessions_grid").num_columns(6).striped(true).spacing([16.0, 4.0]).show(ui, |ui| {
                    for h in ["Protocol", "User", "From", "Connected", "Transferred", "Last action"] {
                        ui.label(RichText::new(h).weak().small());
                    }
                    ui.end_row();
                    let now = chrono::Local::now();
                    for s in &sessions {
                        let color = if s.protocol == "FTP" { WARN } else { GO };
                        ui.label(RichText::new(s.protocol).color(color).strong()).on_hover_text(if s.protocol == "FTP" {
                            "Not encrypted"
                        } else {
                            "Encrypted"
                        });
                        ui.label(&s.user);
                        ui.label(RichText::new(&s.peer).monospace());
                        ui.label(friendly_duration((now - s.since).num_seconds().max(0) as u64));
                        ui.label(format!("⬇ {}  ⬆ {}", human_bytes(s.downloaded), human_bytes(s.uploaded)));
                        ui.label(RichText::new(&s.last_action).weak());
                        ui.end_row();
                    }
                });
            });
        });
    }

    fn log_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Activity").strong().size(15.0));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Clear").clicked() {
                        self.shared.clear_log();
                    }
                    if ui.small_button("📋 Copy all").clicked() {
                        let text = self
                            .shared
                            .lock()
                            .log
                            .iter()
                            .map(|e| format!("{} {:<5} {}", e.time.format("%Y-%m-%d %H:%M:%S"), e.level.tag(), e.text))
                            .collect::<Vec<_>>()
                            .join("\n");
                        self.copy(ctx, text);
                    }
                    ui.add(egui::TextEdit::singleline(&mut self.log_filter).hint_text("🔍 Filter").desired_width(160.0));
                });
            });
            ui.separator();
            let filter = self.log_filter.to_lowercase();
            let entries: Vec<_> = {
                let g = self.shared.lock();
                g.log.iter().filter(|e| filter.is_empty() || e.text.to_lowercase().contains(&filter)).cloned().collect()
            };
            let row_height = ui.text_style_height(&TextStyle::Body) + 4.0;
            egui::ScrollArea::vertical()
                .id_salt("log")
                .stick_to_bottom(true)
                .auto_shrink([false, false])
                .show_rows(ui, row_height, entries.len(), |ui, range| {
                    for e in &entries[range] {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(e.time.format("%H:%M:%S").to_string()).monospace().weak());
                            let (color, tag) = match e.level {
                                Level::Info => (ui.visuals().weak_text_color(), "•"),
                                Level::Success => (GO, "✔"),
                                Level::Transfer => (TEAL, "⬍"),
                                Level::Warn => (WARN, "⚠"),
                                Level::Error => (STOP, "✖"),
                            };
                            ui.label(RichText::new(tag).color(color));
                            let text = RichText::new(&e.text);
                            let text = match e.level {
                                Level::Warn => text.color(WARN),
                                Level::Error => text.color(STOP),
                                _ => text,
                            };
                            ui.label(text);
                        });
                    }
                });
        });
    }
}

// ---------------------------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------------------------

fn friendly_duration(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m {}s", secs / 60, secs % 60),
        _ => format!("{}h {}m", secs / 3600, (secs % 3600) / 60),
    }
}

fn open_in_file_manager(path: &Path) {
    #[cfg(windows)]
    let cmd = "explorer";
    #[cfg(target_os = "macos")]
    let cmd = "open";
    #[cfg(all(unix, not(target_os = "macos")))]
    let cmd = "xdg-open";
    let _ = std::process::Command::new(cmd).arg(path).spawn();
}

/// Uses Segoe UI (and Cascadia Mono or Consolas) on Windows for a native look, keeping egui's
/// own fonts as a fallback for symbols.
fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
    let font_dir = PathBuf::from(windir).join("Fonts");
    let mut add = |name: &str, files: &[&str], family: FontFamily| {
        for f in files {
            if let Ok(bytes) = std::fs::read(font_dir.join(f)) {
                fonts.font_data.insert(name.to_owned(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
                fonts.families.entry(family).or_default().insert(0, name.to_owned());
                return;
            }
        }
    };
    add("ui", &["segoeui.ttf"], FontFamily::Proportional);
    add("mono", &["CascadiaMono.ttf", "consola.ttf"], FontFamily::Monospace);
    ctx.set_fonts(fonts);
}

fn setup_style(ctx: &egui::Context) {
    ctx.all_styles_mut(|style| {
        style.text_styles.insert(TextStyle::Body, FontId::proportional(14.0));
        style.text_styles.insert(TextStyle::Button, FontId::proportional(14.0));
        style.text_styles.insert(TextStyle::Small, FontId::proportional(12.0));
        style.text_styles.insert(TextStyle::Monospace, FontId::monospace(13.0));
        style.spacing.item_spacing = Vec2::new(8.0, 6.0);
        style.spacing.button_padding = Vec2::new(10.0, 5.0);
        style.spacing.interact_size.y = 26.0;
        let v = &mut style.visuals;
        v.selection.bg_fill = ACCENT;
        v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
        v.hyperlink_color = ACCENT;
        for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open, &mut v.widgets.noninteractive] {
            w.corner_radius = CornerRadius::same(6);
        }
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT);
    });
}
