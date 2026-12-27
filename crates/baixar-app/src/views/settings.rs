//! macOS Sequoia / Tahoe Inset-Grouped Settings view rendered inline in Main Body (`max-w: 780px`).

use cpui::{FileDialog, IconName, Scrollbar, Ui};
use baixar_core::{
    ByteUnitSystem, CoreCommand, CoreHandle, CoreSnapshot, FileDeletionMode, Language,
    ProxyProtocol, ThemeMode, TurtleMode,
};

use crate::i18n::Strings;
use crate::macos_glass::sync_native_appearance;
use crate::state::{SettingsDraft, SettingsTab};
use crate::theme::{GlassTokens, PALETTE_16, to_cpui_appearance};
use crate::views::glass::{
    PillStyle, glass_badge, glass_segmented, inset_divider, inset_group, inset_row, pill_button,
    shorten_home_path,
};

#[derive(Debug, Clone, Copy, Default)]
pub struct SettingsLiveChanges {
    pub theme: Option<ThemeMode>,
    pub language: Option<Language>,
}

pub fn render_settings(
    ui: &mut Ui<'_>,
    snap: &CoreSnapshot,
    draft: &mut SettingsDraft,
    tab: &mut SettingsTab,
    core: &CoreHandle,
    g: &GlassTokens,
    s: Strings,
) -> SettingsLiveChanges {
    let mut live_changes = SettingsLiveChanges::default();

    if let Some([dir]) = ui.file_dialog_result("settings_default_save_dir") {
        draft.settings.general.default_save_dir = dir.to_string_lossy().into_owned();
        draft.dirty = true;
    }

    ui.scroll()
        .fill()
        .scrollbar(Scrollbar::Hover)
        .pr(4)
        .children(|ui| {
            ui.column()
                .w_fill()
                .max_w(740)
                .self_center()
                .px(24)
                .pt(18)
                .pb(28)
                .gap(18)
                .children(|ui| {
                    // Page header + Save/Revert pill CTAs.
                    ui.row().w_fill().items_center().gap(10).children(|ui| {
                        ui.column().gap(2).children(|ui| {
                            ui.row().items_center().gap(8).children(|ui| {
                                ui.text(s.pick("偏好设置", "Settings"))
                                    .text_size(24)
                                    .font_bold()
                                    .text_color(g.text);
                                if draft.dirty {
                                    glass_badge(
                                        ui,
                                        s.pick("有未保存修改", "Unsaved"),
                                        g.warning.alpha(0.15),
                                        g.warning_text,
                                    );
                                }
                            });
                            ui.text(format!(
                                "{}: {}",
                                s.pick("数据目录", "Data Directory"),
                                shorten_home_path(&core.data_dir().to_string_lossy())
                            ))
                            .text_size(12)
                            .text_color(g.text_muted)
                            .truncate();
                        });

                        ui.spacer();

                        if draft.dirty
                            && pill_button(
                                ui,
                                s.pick("撤销修改", "Revert"),
                                None,
                                PillStyle::Glass,
                                false,
                                g,
                            )
                        {
                            *draft = SettingsDraft::from_settings(&snap.settings);
                        }

                        if pill_button(
                            ui,
                            s.pick("保存设置", "Save Settings"),
                            Some(IconName::Save),
                            PillStyle::Primary,
                            false,
                            g,
                        ) {
                            let built = draft.build_settings();
                            ui.set_appearance(to_cpui_appearance(built.general.theme));
                            sync_native_appearance(ui, built.general.theme);
                            live_changes.theme = Some(built.general.theme);
                            live_changes.language = Some(built.general.language);
                            core.send(CoreCommand::UpdateSettings(Box::new(built)));
                            draft.dirty = false;
                            ui.toast(s.pick("设置已保存", "Settings saved")).success();
                        }
                    });

                    // Floating-white native macOS Segmented Tab Bar (Spec §5.3).
                    ui.row().w_fill().items_center().children(|ui| {
                        glass_segmented(
                            ui,
                            tab,
                            &[
                                (SettingsTab::General, s.pick("通用与外观", "General")),
                                (SettingsTab::Download, s.pick("下载引擎", "Downloads")),
                                (SettingsTab::SpeedLimit, s.pick("带宽限速", "Speed Limit")),
                                (
                                    SettingsTab::BitTorrentProxy,
                                    s.pick("BT 与代理", "BT & Proxy"),
                                ),
                            ],
                            g,
                        );
                    });

                    match *tab {
                        SettingsTab::General => {
                            render_general_tab(ui, snap, draft, core, &mut live_changes, g, s);
                        }
                        SettingsTab::Download => render_download_tab(ui, draft, g, s),
                        SettingsTab::SpeedLimit => render_speed_limit_tab(ui, draft, g, s),
                        SettingsTab::BitTorrentProxy => {
                            render_bt_proxy_tab(ui, snap, draft, core, g, s)
                        }
                    }
                });
        });

    live_changes
}

fn render_general_tab(
    ui: &mut Ui<'_>,
    snap: &CoreSnapshot,
    draft: &mut SettingsDraft,
    core: &CoreHandle,
    live_changes: &mut SettingsLiveChanges,
    g: &GlassTokens,
    s: Strings,
) {
    let general = &mut draft.settings.general;

    inset_group(ui, s.pick("外观与基础", "Appearance & General"), g, |ui| {
        // Default save folder row.
        inset_row(
            ui,
            PALETTE_16[0],
            IconName::FolderOpen,
            s.pick("默认下载目录", "Default Save Directory"),
            Some(&shorten_home_path(&general.default_save_dir)),
            g,
            |ui| {
                if pill_button(
                    ui,
                    s.pick("选择目录…", "Choose…"),
                    Some(IconName::FolderOpen),
                    PillStyle::Glass,
                    false,
                    g,
                ) {
                    let mut dlg = FileDialog::open_folder();
                    if !general.default_save_dir.is_empty() {
                        dlg = dlg.directory(&general.default_save_dir);
                    }
                    ui.show_file_dialog("settings_default_save_dir", dlg);
                }
            },
        );
        inset_divider(ui, g);

        // Theme appearance row (applied and persisted immediately).
        inset_row(
            ui,
            PALETTE_16[3],
            IconName::Palette,
            s.pick("主题外观", "Appearance"),
            Some(s.pick("实时生效，浅色与深色 Liquid Glass 同等通透", "Applies immediately — Liquid Glass Light / Dark / System")),
            g,
            |ui| {
                if glass_segmented(
                    ui,
                    &mut general.theme,
                    &[
                        (ThemeMode::System, s.pick("跟随系统", "Auto")),
                        (ThemeMode::Light, s.pick("浅色", "Light")),
                        (ThemeMode::Dark, s.pick("深色", "Dark")),
                    ],
                    g,
                ) {
                    let chosen = general.theme;
                    ui.set_appearance(to_cpui_appearance(chosen));
                    sync_native_appearance(ui, chosen);
                    live_changes.theme = Some(chosen);
                    let mut persisted = (*snap.settings).clone();
                    persisted.general.theme = chosen;
                    persisted.general.language = general.language;
                    core.send(CoreCommand::UpdateSettings(Box::new(persisted)));
                }
            },
        );
        inset_divider(ui, g);

        // Language row (applied and persisted immediately for both UI and tray menu).
        inset_row(
            ui,
            PALETTE_16[6],
            IconName::Globe,
            s.pick("界面语言", "Display Language"),
            Some(s.pick("实时生效，同步切换托盘菜单与面板语言", "Applies immediately to tray menu and main panel")),
            g,
            |ui| {
                if glass_segmented(
                    ui,
                    &mut general.language,
                    &[(Language::ZhCn, "简体中文"), (Language::EnUs, "English")],
                    g,
                ) {
                    let chosen = general.language;
                    live_changes.language = Some(chosen);
                    let mut persisted = (*snap.settings).clone();
                    persisted.general.language = chosen;
                    persisted.general.theme = general.theme;
                    core.send(CoreCommand::UpdateSettings(Box::new(persisted)));
                }
            },
        );
        inset_divider(ui, g);

        // Byte units row.
        inset_row(
            ui,
            PALETTE_16[1],
            IconName::HardDrive,
            s.pick("容量换算单位", "Byte Unit System"),
            Some(s.pick("十进制 (1000) 或二进制 (1024)", "Decimal (1000) or Binary (1024)")),
            g,
            |ui| {
                if glass_segmented(
                    ui,
                    &mut general.byte_unit_system,
                    &[
                        (ByteUnitSystem::Decimal, "KB / MB"),
                        (ByteUnitSystem::Binary, "KiB / MiB"),
                    ],
                    g,
                ) {
                    draft.dirty = true;
                }
            },
        );
        inset_divider(ui, g);

        // File deletion mode row.
        inset_row(
            ui,
            PALETTE_16[5],
            IconName::Trash,
            s.pick("删除文件策略", "File Deletion"),
            Some(s.pick("默认优先移至系统废纸篓以防误删", "Prefer system Trash for safety")),
            g,
            |ui| {
                if glass_segmented(
                    ui,
                    &mut general.file_deletion_mode,
                    &[
                        (FileDeletionMode::Trash, s.pick("移至废纸篓", "Trash")),
                        (FileDeletionMode::Permanent, s.pick("永久删除", "Permanent")),
                    ],
                    g,
                ) {
                    draft.dirty = true;
                }
            },
        );
    });

    inset_group(ui, s.pick("菜单栏托盘与通知", "Menu Bar & Notifications"), g, |ui| {
        inset_row(
            ui,
            PALETTE_16[7],
            IconName::Zap,
            s.pick("菜单栏实时网速 (macOS)", "Menu Bar Speedometer (macOS)"),
            Some(s.pick("在顶部菜单栏托盘旁实时展示 ↓ / ↑ 速率", "Display live ↓ / ↑ speed next to tray icon")),
            g,
            |ui| {
                if ui.switch(&mut general.tray_speedometer, "").changed() {
                    draft.dirty = true;
                }
            },
        );
        inset_divider(ui, g);

        inset_row(
            ui,
            PALETTE_16[4],
            IconName::Bell,
            s.pick("下载完成时发送系统通知", "Notify on Completion"),
            None,
            g,
            |ui| {
                if ui.switch(&mut general.notify_on_complete, "").changed() {
                    draft.dirty = true;
                }
            },
        );
        inset_divider(ui, g);

        inset_row(
            ui,
            PALETTE_16[2],
            IconName::FileOpen,
            s.pick("下载完成后自动打开文件", "Auto-open File on Completion"),
            Some(s.pick(
                "默认关闭，开启后在任务完成时使用系统默认应用打开",
                "Off by default; opens completed files with default system app",
            )),
            g,
            |ui| {
                if ui.switch(&mut general.auto_open_on_complete, "").changed() {
                    draft.dirty = true;
                }
            },
        );
        inset_divider(ui, g);

        inset_row(
            ui,
            PALETTE_16[15],
            IconName::Warning,
            s.pick("下载失败时发送系统通知", "Notify on Failure"),
            None,
            g,
            |ui| {
                if ui.switch(&mut general.notify_on_error, "").changed() {
                    draft.dirty = true;
                }
            },
        );
        inset_divider(ui, g);

        inset_row(
            ui,
            PALETTE_16[8],
            IconName::Clipboard,
            s.pick("新建任务时自动读取剪贴板链接", "Auto-fill Clipboard Links"),
            Some(s.pick("识别 HTTP/HTTPS、Magnet、InfoHash 与 cURL", "Detects HTTP, Magnet, InfoHash & cURL")),
            g,
            |ui| {
                if ui.switch(&mut general.autofill_clipboard, "").changed() {
                    draft.dirty = true;
                }
            },
        );
    });

    let browser = &mut draft.settings.browser;
    let browser_port_text = &mut draft.browser_port_text;
    let mut browser_dirty = false;
    inset_group(
        ui,
        s.pick(
            "浏览器扩展接管 (Chrome / Edge / Arc)",
            "Browser Extension Bridge",
        ),
        g,
        |ui| {
            inset_row(
                ui,
                PALETTE_16[9],
                IconName::Globe,
                s.pick("启用本地浏览器接管服务", "Enable Local Browser Bridge"),
                Some(s.pick(
                    "监听 127.0.0.1 本地端口，接收 Chrome 插件拦截的下载请求",
                    "Listens on 127.0.0.1 to accept downloads intercepted by Chrome extension",
                )),
                g,
                |ui| {
                    if ui.switch(&mut browser.enabled, "").changed() {
                        browser_dirty = true;
                    }
                },
            );
            if browser.enabled {
                inset_divider(ui, g);
                ui.column().w_fill().px(16).py(12).gap(10).children(|ui| {
                    ui.row().w_fill().gap(10).children(|ui| {
                        ui.column().w(140).gap(4).children(|ui| {
                            ui.text(s.pick("本地端口 (127.0.0.1)", "Local Port (127.0.0.1)"))
                                .text_size(11.5)
                                .text_color(g.text_muted);
                            if ui
                                .text_input(browser_port_text)
                                .placeholder("21300")
                                .changed()
                            {
                                browser_dirty = true;
                            }
                        });
                        ui.column().w_fill().gap(4).children(|ui| {
                            ui.text(s.pick("接口校验密钥（可选）", "API Secret Token (optional)"))
                                .text_size(11.5)
                                .text_color(g.text_muted);
                            if ui
                                .text_input(&mut browser.token)
                                .password()
                                .placeholder(s.pick(
                                    "留空则仅校验浏览器扩展 Origin",
                                    "Leave empty to verify extension Origin only",
                                ))
                                .changed()
                            {
                                browser_dirty = true;
                            }
                        });
                    });
                });
            }
        },
    );
    if browser_dirty {
        draft.dirty = true;
    }
}

fn render_download_tab(
    ui: &mut Ui<'_>,
    draft: &mut SettingsDraft,
    g: &GlassTokens,
    s: Strings,
) {
    let d = &mut draft.settings.download;

    inset_group(ui, s.pick("并发与分片策略", "Concurrency & Splitting"), g, |ui| {
        inset_row(
            ui,
            PALETTE_16[0],
            IconName::Layers,
            s.pick("最大同时下载任务数", "Max Concurrent Downloads"),
            Some(s.pick("超出上限的任务自动进入排队队列", "Extra tasks queue automatically")),
            g,
            |ui| {
                if ui
                    .number_input(&mut d.max_concurrent_downloads, 1..=32)
                    .w(96)
                    .changed()
                {
                    draft.dirty = true;
                }
            },
        );
        inset_divider(ui, g);

        inset_row(
            ui,
            PALETTE_16[10],
            IconName::Cpu,
            s.pick("单任务默认 HTTP 分片数", "Default HTTP Split Connections"),
            Some(s.pick("对支持 Range 的直链启用并行分片下载", "Parallel Range connections per HTTP file")),
            g,
            |ui| {
                if ui.number_input(&mut d.split, 1..=32).w(96).changed() {
                    draft.dirty = true;
                }
            },
        );
        inset_divider(ui, g);

        inset_row(
            ui,
            PALETTE_16[8],
            IconName::Globe,
            "User-Agent",
            Some(s.pick("HTTP 请求默认客户端标识", "Default HTTP request User-Agent")),
            g,
            |ui| {
                ui.row().w(280).children(|ui| {
                    if ui.text_input(&mut d.user_agent).changed() {
                        draft.dirty = true;
                    }
                });
            },
        );
    });

    inset_group(ui, s.pick("超时与重试容错", "Timeouts & Retries"), g, |ui| {
        inset_row(
            ui,
            PALETTE_16[2],
            IconName::Clock,
            s.pick("连接超时 (秒)", "Connect Timeout (s)"),
            None,
            g,
            |ui| {
                if ui
                    .number_input(&mut d.connect_timeout_secs, 3..=300)
                    .w(96)
                    .changed()
                {
                    draft.dirty = true;
                }
            },
        );
        inset_divider(ui, g);

        inset_row(
            ui,
            PALETTE_16[7],
            IconName::Timer,
            s.pick("读取超时 (秒)", "Read Timeout (s)"),
            None,
            g,
            |ui| {
                if ui
                    .number_input(&mut d.socket_timeout_secs, 5..=600)
                    .w(96)
                    .changed()
                {
                    draft.dirty = true;
                }
            },
        );
        inset_divider(ui, g);

        inset_row(
            ui,
            PALETTE_16[4],
            IconName::Refresh,
            s.pick("分片最大重试次数", "Max Segment Retries"),
            None,
            g,
            |ui| {
                if ui.number_input(&mut d.max_tries, 1..=50).w(96).changed() {
                    draft.dirty = true;
                }
            },
        );
        inset_divider(ui, g);

        inset_row(
            ui,
            PALETTE_16[11],
            IconName::Clock,
            s.pick("重试退避基数 (秒)", "Retry Backoff Base (s)"),
            None,
            g,
            |ui| {
                if ui
                    .number_input(&mut d.retry_wait_secs, 1..=120)
                    .w(96)
                    .changed()
                {
                    draft.dirty = true;
                }
            },
        );
    });
}

fn render_speed_limit_tab(
    ui: &mut Ui<'_>,
    draft: &mut SettingsDraft,
    g: &GlassTokens,
    s: Strings,
) {
    inset_group(ui, s.pick("三档限速配置", "Speed Limit Profiles"), g, |ui| {
        inset_row(
            ui,
            PALETTE_16[7],
            IconName::Zap,
            s.pick("当前生效模式", "Active Mode"),
            Some(s.pick("随时可在托盘菜单或底栏一键切换", "Cycle anytime from tray menu or bottom bar")),
            g,
            |ui| {
                if glass_segmented(
                    ui,
                    &mut draft.settings.speed_limit.turtle,
                    &[
                        (TurtleMode::Off, s.turtle_label(TurtleMode::Off)),
                        (TurtleMode::On, s.turtle_label(TurtleMode::On)),
                        (TurtleMode::Auto, s.turtle_label(TurtleMode::Auto)),
                    ],
                    g,
                ) {
                    draft.dirty = true;
                }
            },
        );
        inset_divider(ui, g);

        inset_row(
            ui,
            PALETTE_16[0],
            IconName::DownloadLine,
            s.pick("常规档上限 (KB/s)", "Normal Mode Caps (KB/s)"),
            Some(s.pick("留空或填 0 表示不限速", "Leave blank or 0 for unlimited")),
            g,
            |ui| {
                ui.row().gap(8).items_center().children(|ui| {
                    ui.row().w(110).children(|ui| {
                        if ui
                            .text_input(&mut draft.base_dl_kbps)
                            .placeholder(s.pick("下载 ∞", "Down ∞"))
                            .changed()
                        {
                            draft.dirty = true;
                        }
                    });
                    ui.row().w(110).children(|ui| {
                        if ui
                            .text_input(&mut draft.base_ul_kbps)
                            .placeholder(s.pick("上传 ∞", "Up ∞"))
                            .changed()
                        {
                            draft.dirty = true;
                        }
                    });
                });
            },
        );
        inset_divider(ui, g);

        inset_row(
            ui,
            PALETTE_16[2],
            IconName::Timer,
            s.pick("限速档上限 (KB/s)", "Limited Mode Caps (KB/s)"),
            Some(s.pick("手动开启限速或处于定时时段时生效", "Applied during manual limit or schedule")),
            g,
            |ui| {
                ui.row().gap(8).items_center().children(|ui| {
                    ui.row().w(110).children(|ui| {
                        if ui
                            .text_input(&mut draft.alt_dl_kbps)
                            .placeholder("↓ 512")
                            .changed()
                        {
                            draft.dirty = true;
                        }
                    });
                    ui.row().w(110).children(|ui| {
                        if ui
                            .text_input(&mut draft.alt_ul_kbps)
                            .placeholder("↑ 64")
                            .changed()
                        {
                            draft.dirty = true;
                        }
                    });
                });
            },
        );
    });

    inset_group(
        ui,
        s.pick("自动模式：定时与自适应余量", "Auto Mode: Schedule & Adaptive"),
        g,
        |ui| {
            inset_row(
                ui,
                PALETTE_16[3],
                IconName::Clock,
                s.pick("启用定时低速时段", "Scheduled Low-Speed Window"),
                Some(s.pick("支持跨午夜时段（如 23:00 → 07:00）", "Supports overnight wrap windows")),
                g,
                |ui| {
                    if ui
                        .switch(&mut draft.settings.speed_limit.schedule.enabled, "")
                        .changed()
                    {
                        draft.dirty = true;
                    }
                },
            );
            if draft.settings.speed_limit.schedule.enabled {
                inset_divider(ui, g);
                inset_row(
                    ui,
                    PALETTE_16[14],
                    IconName::Calendar,
                    s.pick("生效时间区间 (HH:MM)", "Active Window (HH:MM)"),
                    None,
                    g,
                    |ui| {
                        ui.row().gap(8).items_center().children(|ui| {
                            ui.row().w(92).children(|ui| {
                                if ui
                                    .text_input(&mut draft.settings.speed_limit.schedule.from)
                                    .changed()
                                {
                                    draft.dirty = true;
                                }
                            });
                            ui.text("→").text_color(g.text_muted);
                            ui.row().w(92).children(|ui| {
                                if ui
                                    .text_input(&mut draft.settings.speed_limit.schedule.to)
                                    .changed()
                                {
                                    draft.dirty = true;
                                }
                            });
                        });
                    },
                );
            }

            inset_divider(ui, g);

            inset_row(
                ui,
                PALETTE_16[1],
                IconName::ShieldCheck,
                s.pick("自适应带宽余量上限", "Adaptive Bandwidth Headroom"),
                Some(s.pick("自动按物理带宽比例封顶，避免占满日常上网带宽", "Caps total throughput to preserve browsing responsiveness")),
                g,
                |ui| {
                    if ui
                        .switch(&mut draft.settings.speed_limit.adaptive.enabled, "")
                        .changed()
                    {
                        draft.dirty = true;
                    }
                },
            );
            if draft.settings.speed_limit.adaptive.enabled {
                inset_divider(ui, g);
                inset_row(
                    ui,
                    PALETTE_16[10],
                    IconName::Wifi,
                    s.pick("物理下行 (Mbps) 与使用比例 (%)", "Link Down (Mbps) & Headroom (%)"),
                    None,
                    g,
                    |ui| {
                        ui.row().gap(8).items_center().children(|ui| {
                            ui.row().w(96).children(|ui| {
                                if ui
                                    .text_input(&mut draft.adaptive_dl_mbps)
                                    .placeholder("Mbps")
                                    .changed()
                                {
                                    draft.dirty = true;
                                }
                            });
                            if ui
                                .number_input(
                                    &mut draft.settings.speed_limit.adaptive.headroom_percent,
                                    10..=100,
                                )
                                .w(88)
                                .changed()
                            {
                                draft.dirty = true;
                            }
                        });
                    },
                );
            }
        },
    );
}

fn render_bt_proxy_tab(
    ui: &mut Ui<'_>,
    snap: &CoreSnapshot,
    draft: &mut SettingsDraft,
    core: &CoreHandle,
    g: &GlassTokens,
    s: Strings,
) {
    inset_group(ui, "BitTorrent & Trackers", g, |ui| {
        inset_row(
            ui,
            PALETTE_16[3],
            IconName::Globe,
            s.pick("启用 DHT 去中心化网络", "Enable DHT Network"),
            Some(s.pick("无 Tracker 时也能发现磁力与种子节点", "Peer discovery without trackers")),
            g,
            |ui| {
                if ui
                    .switch(&mut draft.settings.download.dht_enabled, "")
                    .changed()
                {
                    draft.dirty = true;
                }
            },
        );
        inset_divider(ui, g);

        inset_row(
            ui,
            PALETTE_16[8],
            IconName::Server,
            s.pick("监听端口与最大节点数", "Listen Port & Max Peers"),
            None,
            g,
            |ui| {
                ui.row().gap(8).items_center().children(|ui| {
                    ui.row().w(92).children(|ui| {
                        if ui.text_input(&mut draft.bt_port_text).changed() {
                            draft.dirty = true;
                        }
                    });
                    if ui
                        .number_input(&mut draft.settings.download.bt_max_peers, 8..=500)
                        .w(92)
                        .changed()
                    {
                        draft.dirty = true;
                    }
                });
            },
        );
        inset_divider(ui, g);

        inset_row(
            ui,
            PALETTE_16[4],
            IconName::UploadLine,
            s.pick("做种目标分享率 / 时长 (分钟)", "Target Seed Ratio & Time (min)"),
            Some(s.pick("填 0 表示不限制自动停止做种", "0 disables auto-stop seeding")),
            g,
            |ui| {
                ui.row().gap(8).items_center().children(|ui| {
                    ui.row().w(84).children(|ui| {
                        if ui.text_input(&mut draft.seed_ratio_text).changed() {
                            draft.dirty = true;
                        }
                    });
                    if ui
                        .number_input(&mut draft.settings.download.seed_time_mins, 0..=10080)
                        .w(96)
                        .changed()
                    {
                        draft.dirty = true;
                    }
                });
            },
        );
        inset_divider(ui, g);

        inset_row(
            ui,
            PALETTE_16[1],
            IconName::Refresh,
            s.pick("自动同步公共 Tracker", "Auto-sync Public Trackers"),
            None,
            g,
            |ui| {
                ui.row().gap(8).items_center().children(|ui| {
                    if pill_button(
                        ui,
                        s.pick("立即同步", "Sync"),
                        Some(IconName::Refresh),
                        PillStyle::Glass,
                        snap.tracker_syncing,
                        g,
                    ) {
                        core.send(CoreCommand::SyncTrackers);
                    }
                    if ui
                        .switch(&mut draft.settings.tracker.auto_sync, "")
                        .changed()
                    {
                        draft.dirty = true;
                    }
                });
            },
        );
        inset_divider(ui, g);

        ui.column().w_fill().px(16).py(12).gap(6).children(|ui| {
            ui.text(s.pick("自定义 Tracker（每行一条）", "Custom Trackers (one per line)"))
                .text_size(12)
                .font_medium()
                .text_color(g.text_muted);
            if ui
                .textarea(&mut draft.custom_trackers_text)
                .multiline(3)
                .placeholder("udp://tracker.opentrackr.org:1337/announce")
                .changed()
            {
                draft.dirty = true;
            }
        });
    });

    inset_group(ui, s.pick("网络代理服务器", "Network Proxy"), g, |ui| {
        inset_row(
            ui,
            PALETTE_16[12],
            IconName::ShieldCheck,
            s.pick("启用网络代理", "Enable Proxy Server"),
            Some(s.pick("支持 HTTP / HTTPS / SOCKS5 协议及绕过列表", "Supports HTTP, HTTPS, SOCKS5 & bypass rules")),
            g,
            |ui| {
                if ui.switch(&mut draft.settings.proxy.enabled, "").changed() {
                    draft.dirty = true;
                }
            },
        );

        if draft.settings.proxy.enabled {
            inset_divider(ui, g);
            inset_row(
                ui,
                PALETTE_16[6],
                IconName::Link,
                s.pick("代理协议", "Protocol"),
                None,
                g,
                |ui| {
                    if glass_segmented(
                        ui,
                        &mut draft.settings.proxy.protocol,
                        &[
                            (ProxyProtocol::Http, "HTTP"),
                            (ProxyProtocol::Https, "HTTPS"),
                            (ProxyProtocol::Socks5, "SOCKS5"),
                        ],
                        g,
                    ) {
                        draft.dirty = true;
                    }
                },
            );
            inset_divider(ui, g);

            ui.column().w_fill().px(16).py(12).gap(10).children(|ui| {
                ui.row().w_fill().gap(10).children(|ui| {
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.text(s.pick("主机地址", "Host"))
                            .text_size(11.5)
                            .text_color(g.text_muted);
                        if ui
                            .text_input(&mut draft.settings.proxy.host)
                            .placeholder("127.0.0.1")
                            .changed()
                        {
                            draft.dirty = true;
                        }
                    });
                    ui.column().w(110).gap(4).children(|ui| {
                        ui.text(s.pick("端口", "Port"))
                            .text_size(11.5)
                            .text_color(g.text_muted);
                        if ui.text_input(&mut draft.proxy_port_text).changed() {
                            draft.dirty = true;
                        }
                    });
                });

                ui.row().w_fill().gap(10).children(|ui| {
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.text(s.pick("用户名（可选）", "Username (optional)"))
                            .text_size(11.5)
                            .text_color(g.text_muted);
                        if ui.text_input(&mut draft.settings.proxy.username).changed() {
                            draft.dirty = true;
                        }
                    });
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.text(s.pick("密码（可选）", "Password (optional)"))
                            .text_size(11.5)
                            .text_color(g.text_muted);
                        if ui
                            .text_input(&mut draft.settings.proxy.password)
                            .password()
                            .changed()
                        {
                            draft.dirty = true;
                        }
                    });
                });

                ui.row().w_fill().gap(16).children(|ui| {
                    if ui
                        .checkbox(
                            &mut draft.settings.proxy.apply_to_downloads,
                            s.pick("应用于 HTTP 下载", "Apply to HTTP downloads"),
                        )
                        .changed()
                    {
                        draft.dirty = true;
                    }
                    if ui
                        .checkbox(
                            &mut draft.settings.proxy.apply_to_trackers,
                            s.pick("应用于 Tracker 同步", "Apply to Tracker sync"),
                        )
                        .changed()
                    {
                        draft.dirty = true;
                    }
                });

                ui.column().w_fill().gap(4).children(|ui| {
                    ui.text(s.pick("绕过域名列表（逗号分隔）", "Bypass list (comma-separated)"))
                        .text_size(11.5)
                        .text_color(g.text_muted);
                    if ui.text_input(&mut draft.proxy_bypass_text).changed() {
                        draft.dirty = true;
                    }
                });
            });
        }
    });
}
