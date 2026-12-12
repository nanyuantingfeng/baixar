//! Bilingual UI copy (Simplified Chinese & English).

use baixar_core::{Language, SpeedLimitReason, TaskStatus, TurtleMode};

#[derive(Debug, Clone, Copy)]
pub struct Strings {
    pub zh: bool,
}

impl Strings {
    pub fn of(lang: Language) -> Self {
        Self {
            zh: matches!(lang, Language::ZhCn),
        }
    }

    pub fn pick<'a>(&self, zh: &'a str, en: &'a str) -> &'a str {
        if self.zh { zh } else { en }
    }

    pub fn status_label(&self, status: TaskStatus) -> &'static str {
        match (self.zh, status) {
            (true, TaskStatus::Queued) => "排队中",
            (true, TaskStatus::FetchingMetadata) => "获取元数据",
            (true, TaskStatus::MetadataReady) => "等待选文件",
            (true, TaskStatus::Downloading) => "下载中",
            (true, TaskStatus::Finalizing) => "收尾中",
            (true, TaskStatus::Seeding) => "做种中",
            (true, TaskStatus::Paused) => "已暂停",
            (true, TaskStatus::Completed) => "已完成",
            (true, TaskStatus::Error) => "失败",
            (false, TaskStatus::Queued) => "Queued",
            (false, TaskStatus::FetchingMetadata) => "Metadata",
            (false, TaskStatus::MetadataReady) => "Select files",
            (false, TaskStatus::Downloading) => "Downloading",
            (false, TaskStatus::Finalizing) => "Finalizing",
            (false, TaskStatus::Seeding) => "Seeding",
            (false, TaskStatus::Paused) => "Paused",
            (false, TaskStatus::Completed) => "Completed",
            (false, TaskStatus::Error) => "Error",
        }
    }

    pub fn turtle_label(&self, mode: TurtleMode) -> &'static str {
        match (self.zh, mode) {
            (true, TurtleMode::Off) => "常规",
            (true, TurtleMode::On) => "限速",
            (true, TurtleMode::Auto) => "自动",
            (false, TurtleMode::Off) => "Standard",
            (false, TurtleMode::On) => "Limited",
            (false, TurtleMode::Auto) => "Auto",
        }
    }

    pub fn limit_reason_label(&self, reason: SpeedLimitReason) -> &'static str {
        match (self.zh, reason) {
            (true, SpeedLimitReason::None) => "不限速",
            (true, SpeedLimitReason::Base) => "基础限速",
            (true, SpeedLimitReason::Turtle) => "低速档位",
            (true, SpeedLimitReason::Schedule) => "定时限速生效中",
            (true, SpeedLimitReason::Adaptive) => "自适应限速",
            (false, SpeedLimitReason::None) => "Unlimited",
            (false, SpeedLimitReason::Base) => "Base cap",
            (false, SpeedLimitReason::Turtle) => "Limited preset",
            (false, SpeedLimitReason::Schedule) => "Scheduled cap",
            (false, SpeedLimitReason::Adaptive) => "Adaptive cap",
        }
    }
}
