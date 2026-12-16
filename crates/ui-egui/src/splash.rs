//! 실행 로딩 화면(스플래시): 첫 프레임부터 앱 아이콘·이름·버전·로딩 표시를
//! 메인 창 위에 띄우고, 메인 창이 준비되면(최소 표시 시간이 지나면) 사라진다.
//! 별도 창을 띄우지 않는 오버레이라 창 생성 경로를 건드리지 않는다.

use std::time::Instant;

use photocraft_codecs::{ChannelLayout, SampleType};

const ICON_PNG: &[u8] = include_bytes!("../../../assets/app-icon/hicolor/256x256/apps/ai.storyteller.photocraft.png");

/// 스플래시가 떠 있는 최소 시간(초). 메인 창 첫 프레임이 그려진 뒤부터 잰다.
const SHOW_SECS: f64 = 0.9;
/// 사라지는 페이드 시간(초).
const FADE_SECS: f64 = 0.3;

fn icon_texture(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let id = egui::Id::unique("clickchat-splash-icon");
    if let Some(handle) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return Some(handle);
    }
    let img = photocraft_codecs::decode(ICON_PNG).ok()?.convert(ChannelLayout::Rgba, SampleType::U8);
    if img.data().len() != img.width() as usize * img.height() as usize * 4 {
        return None;
    }
    let color = egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.data());
    let handle = ctx.load_texture("clickchat-splash-icon", color, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, handle.clone()));
    Some(handle)
}

/// 매 프레임 호출한다. 표시 시간이 지나면 아무것도 그리지 않는다.
pub fn show(ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    let start_id = egui::Id::unique("clickchat-splash-start");
    let start = ctx.data_mut(|d| *d.get_temp_mut_or_insert_with(start_id, Instant::now));
    let elapsed = start.elapsed().as_secs_f64();
    if elapsed >= SHOW_SECS + FADE_SECS {
        return;
    }
    ctx.request_repaint();
    let alpha = if elapsed <= SHOW_SECS { 1.0 } else { 1.0 - ((elapsed - SHOW_SECS) / FADE_SECS) as f32 };
    let version = photocraft_engine::build_info::CLICKCHAT_VERSION
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|v| format!("v{v}"))
        .unwrap_or_else(|| photocraft_engine::build_info::long_version());
    let screen = ctx.content_rect();
    egui::Area::new(egui::Id::unique("clickchat-splash"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .interactable(false)
        .show(&ctx, |ui| {
            // 화면 전체를 덮지 않는 작은 로딩 카드만 가운데 띄운다.
            let card = egui::Rect::from_center_size(screen.center(), egui::vec2(340.0, 250.0));
            let bg = egui::Color32::from_rgb(255, 107, 86).gamma_multiply(alpha);
            ui.painter().rect_filled(card, 18.0, bg);
            ui.allocate_rect(card, egui::Sense::hover());
            let center = card.center();
            let coral = egui::Color32::from_rgb(27, 34, 54).gamma_multiply(alpha);
            let white = egui::Color32::WHITE.gamma_multiply(alpha);
            let dim = egui::Color32::from_rgb(255, 225, 218).gamma_multiply(alpha);
            // 아이콘의 점선 선택 영역 테두리.
            {
                let border = egui::Rect::from_center_size(center, egui::vec2(316.0, 226.0));
                let stroke = egui::Stroke::new(2.5, white);
                let dash = 14.0;
                let gap = 10.0;
                let mut x = border.left();
                while x < border.right() {
                    let x2 = (x + dash).min(border.right());
                    ui.painter().line_segment([egui::pos2(x, border.top()), egui::pos2(x2, border.top())], stroke);
                    ui.painter().line_segment([egui::pos2(x, border.bottom()), egui::pos2(x2, border.bottom())], stroke);
                    x += dash + gap;
                }
                let mut y = border.top();
                while y < border.bottom() {
                    let y2 = (y + dash).min(border.bottom());
                    ui.painter().line_segment([egui::pos2(border.left(), y), egui::pos2(border.left(), y2)], stroke);
                    ui.painter().line_segment([egui::pos2(border.right(), y), egui::pos2(border.right(), y2)], stroke);
                    y += dash + gap;
                }
                for corner in [border.left_top(), border.right_top(), border.left_bottom(), border.right_bottom()] {
                    ui.painter().rect_filled(egui::Rect::from_center_size(corner, egui::vec2(12.0, 12.0)), 0.0, white);
                }
            }
            if let Some(icon) = icon_texture(&ctx) {
                let size = egui::vec2(72.0, 72.0);
                let rect = egui::Rect::from_center_size(center + egui::vec2(0.0, -62.0), size);
                ui.painter().image(icon.id(), rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), white);
            }
            let painter = ui.painter();
            painter.text(
                center + egui::vec2(0.0, -8.0),
                egui::Align2::CENTER_CENTER,
                "PhotoJanMang",
                egui::FontId::proportional(26.0),
                white,
            );
            painter.text(
                center + egui::vec2(0.0, 20.0),
                egui::Align2::CENTER_CENTER,
                version,
                egui::FontId::proportional(16.0),
                dim,
            );
            // 로딩 표시: 도는 점 세 개.
            let t = ctx.input(|i| i.time);
            for i in 0..3 {
                let phase = (t * 2.2 + i as f64 * 0.9).sin() * 0.5 + 0.5;
                let r = 4.0 + phase as f32 * 3.0;
                let pos = center + egui::vec2((i as f32 - 1.0) * 24.0, 58.0);
                painter.circle_filled(pos, r, coral.gamma_multiply(0.35 + phase as f32 * 0.65));
            }
            painter.text(
                center + egui::vec2(0.0, 86.0),
                egui::Align2::CENTER_CENTER,
                crate::i18n::t2("Loading…", "불러오는 중…"),
                egui::FontId::proportional(14.0),
                dim,
            );
        });
}
