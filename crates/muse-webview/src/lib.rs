//! 오른쪽 Muse 패널의 내장 웹뷰. Windows에서는 WebView2 자식 창(wry)을
//! 편집기 메인 창에 붙여 muse.ai를 패널 안에 띄우고, 로그인 유지용
//! 사용자 데이터 폴더를 영속시킨다. 다른 플랫폼에서는 비활성이다.

use std::path::PathBuf;

/// 패널 안 웹뷰 영역 (논리 좌표, 부모 창 클라이언트 영역 기준).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

pub struct MuseWebView {
    #[cfg(windows)]
    inner: Option<Inner>,
    error: Option<String>,
}

#[cfg(windows)]
struct Inner {
    view: wry::WebView,
    // WebContext(사용자 데이터 폴더)는 웹뷰보다 오래 살아야 한다.
    _context: wry::WebContext,
}

#[cfg(windows)]
struct Parent(isize);

#[cfg(windows)]
impl raw_window_handle::HasWindowHandle for Parent {
    fn window_handle(&self) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        let hwnd = std::num::NonZeroIsize::new(self.0).ok_or(raw_window_handle::HandleError::Unavailable)?;
        let handle = raw_window_handle::Win32WindowHandle::new(hwnd);
        // SAFETY: 부모 HWND는 편집기 메인 창의 것으로, 웹뷰가 살아 있는 동안
        // 메인 창도 살아 있다. wry는 이 핸들로 자식 창을 만들 뿐 소유하지 않는다.
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(raw_window_handle::RawWindowHandle::Win32(handle)) })
    }
}

#[cfg(windows)]
fn wry_rect(rect: ViewRect) -> wry::Rect {
    wry::Rect {
        position: wry::dpi::LogicalPosition::new(f64::from(rect.x), f64::from(rect.y)).into(),
        size: wry::dpi::LogicalSize::new(f64::from(rect.width.max(1.0)), f64::from(rect.height.max(1.0))).into(),
    }
}

impl MuseWebView {
    /// 부모 창(`parent_hwnd`)에 muse.ai 웹뷰를 자식으로 붙인다.
    /// `data_dir`는 WebView2 사용자 데이터 폴더로, 로그인 쿠키가 여기 남아
    /// 앱을 껐다 켜도 로그인이 유지된다.
    pub fn new(parent_hwnd: isize, data_dir: PathBuf, rect: ViewRect, dark: bool) -> Self {
        #[cfg(windows)]
        {
            let _ = std::fs::create_dir_all(&data_dir);
            let mut context = wry::WebContext::new(Some(data_dir));
            let bg = if dark { (0x18, 0x18, 0x18, 255) } else { (0xF5, 0xF5, 0xF5, 255) };
            let built = wry::WebViewBuilder::with_web_context(&mut context)
                .with_url("https://muse.ai")
                .with_bounds(wry_rect(rect))
                .with_background_color(bg)
                .with_hotkeys_zoom(true)
                .build_as_child(&Parent(parent_hwnd));
            if let Ok(view) = &built {
                // 좁은 스트립에 맞게 90%로 시작, Ctrl +/- 로 조절 가능.
                let _ = view.zoom(0.9);
            }
            match built {
                Ok(view) => Self { inner: Some(Inner { view, _context: context }), error: None },
                Err(e) => Self { inner: None, error: Some(format!("WebView2를 띄우지 못했어요: {e}")) },
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (parent_hwnd, data_dir, rect, dark);
            Self { error: Some("내장 웹뷰는 Windows에서만 돼요.".into()) }
        }
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn set_bounds(&self, rect: ViewRect) {
        #[cfg(windows)]
        if let Some(inner) = &self.inner {
            let _ = inner.view.set_bounds(wry_rect(rect));
        }
        #[cfg(not(windows))]
        let _ = rect;
    }

    pub fn set_dark(&self, dark: bool) {
        #[cfg(windows)]
        if let Some(inner) = &self.inner {
            let bg = if dark { (0x18, 0x18, 0x18, 255) } else { (0xF5, 0xF5, 0xF5, 255) };
            let _ = inner.view.set_background_color(bg);
        }
        #[cfg(not(windows))]
        let _ = dark;
    }

    pub fn focus_parent(&self) {
        #[cfg(windows)]
        if let Some(inner) = &self.inner {
            let _ = inner.view.focus_parent();
        }
    }

    pub fn set_visible(&self, visible: bool) {
        #[cfg(windows)]
        if let Some(inner) = &self.inner {
            let _ = inner.view.set_visible(visible);
        }
        #[cfg(not(windows))]
        let _ = visible;
    }
}
