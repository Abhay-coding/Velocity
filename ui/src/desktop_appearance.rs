use std::time::Duration;

use slint::{Color, Timer, TimerMode};
use windows::{
    Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_SINGLETHREADED},
    UI::ViewManagement::{UIColorType, UISettings},
};
use windows_sys::Win32::{
    Graphics::Gdi::{
        GetSysColor, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT,
    },
    UI::{
        Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
        WindowsAndMessaging::{
            SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SPI_GETHIGHCONTRAST,
        },
    },
};

use crate::Theme;

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Appearance {
    pub dark: bool,
    contrast: bool,
    motion: bool,
    scale: f32,
    colors: [Color; 4],
    accents: [Color; 2],
}

pub struct Watcher {
    _timer: Timer,
    _apartment: Apartment,
}

struct Apartment(bool);

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { RoUninitialize() };
        }
    }
}

impl Appearance {
    fn read(settings: Option<&UISettings>) -> Self {
        let mut contrast = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        let mut animation: i32 = 1;
        unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                contrast.cbSize,
                (&mut contrast as *mut HIGHCONTRASTW).cast(),
                0,
            );
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                (&mut animation as *mut i32).cast(),
                0,
            );
        }
        let scale = settings
            .and_then(|settings| settings.TextScaleFactor().ok())
            .unwrap_or(1.0);
        let accents = [UIColorType::AccentLight2, UIColorType::AccentDark2]
            .into_iter()
            .zip([
                Color::from_rgb_u8(136, 189, 242),
                Color::from_rgb_u8(40, 91, 135),
            ])
            .map(|(variant, fallback)| {
                settings
                    .and_then(|settings| settings.GetColorValue(variant).ok())
                    .map(|color| Color::from_rgb_u8(color.R, color.G, color.B))
                    .unwrap_or(fallback)
            })
            .collect::<Vec<_>>();
        let accents = [accents[0], accents[1]];
        #[cfg(feature = "desktop-acceptance")]
        if std::env::var_os("VELOCITY_ACCESSIBILITY_ACCEPTANCE").is_some() {
            return Self {
                dark: true,
                contrast: true,
                motion: false,
                scale: 1.5,
                accents,
                colors: [
                    Color::from_rgb_u8(0, 0, 0),
                    Color::from_rgb_u8(255, 255, 255),
                    Color::from_rgb_u8(255, 255, 0),
                    Color::from_rgb_u8(0, 0, 0),
                ],
            };
        }
        Self {
            dark: settings
                .and_then(|settings| settings.GetColorValue(UIColorType::Background).ok())
                .is_none_or(|color| {
                    u16::from(color.R) + u16::from(color.G) + u16::from(color.B) < 384
                }),
            contrast: contrast.dwFlags & HCF_HIGHCONTRASTON != 0,
            motion: animation != 0,
            scale: scale.clamp(1.0, 2.25) as f32,
            accents,
            colors: [
                COLOR_WINDOW,
                COLOR_WINDOWTEXT,
                COLOR_HIGHLIGHT,
                COLOR_HIGHLIGHTTEXT,
            ]
            .map(|index| {
                let value = unsafe { GetSysColor(index) };
                Color::from_rgb_u8(value as u8, (value >> 8) as u8, (value >> 16) as u8)
            }),
        }
    }

    pub fn apply(self, theme: &Theme<'_>) {
        let [window, text, highlight, highlighted_text] = self.colors;
        theme.set_system_canvas(window);
        theme.set_system_ink(text);
        theme.set_system_highlight(highlight);
        theme.set_system_highlight_ink(highlighted_text);
        theme.set_windows_accent_on_dark(self.accents[0]);
        theme.set_windows_accent_on_light(self.accents[1]);
        theme.set_high_contrast(self.contrast);
        theme.set_windows_reduce_motion(!self.motion);
        theme.set_windows_text_scale(self.scale);
    }
}

pub fn watch(apply: impl Fn(Appearance) + 'static) -> Watcher {
    let apartment = Apartment(unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.is_ok());
    let settings = UISettings::new().ok();
    let initial = Appearance::read(settings.as_ref());
    apply(initial);
    let last = std::cell::Cell::new(initial);
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(750), move || {
        let current = Appearance::read(settings.as_ref());
        if last.replace(current) != current {
            apply(current);
        }
    });
    Watcher {
        _timer: timer,
        _apartment: apartment,
    }
}
