//! Fluent 2。寸法は DIP、色は GDI の COLORREF。描画直前にだけ DPI 変換する。
pub mod global {
    pub mod space {
        pub const NONE: i32 = 0;
        pub const XXS: i32 = 2;
        pub const XS: i32 = 4;
        pub const S_NUDGE: i32 = 6;
        pub const S: i32 = 8;
        pub const M_NUDGE: i32 = 10;
        pub const M: i32 = 12;
        pub const L: i32 = 16;
        pub const XL: i32 = 20;
        pub const XXL: i32 = 24;
        pub const XXXL: i32 = 32;
    }
    pub mod radius {
        pub const NONE: i32 = 0;
        pub const SMALL: i32 = 2;
        pub const MEDIUM: i32 = 4;
        pub const LARGE: i32 = 8;
        pub const XLARGE: i32 = 12;
        pub const fn pill(height: i32) -> i32 {
            height / 2
        }
    }
    pub mod stroke {
        pub const THIN: i32 = 1;
        pub const THICK: i32 = 2;
    }
    pub mod typography {
        pub const VARIABLE: &str = "Segoe UI Variable";
        pub const VARIABLE_TEXT: &str = "Segoe UI Variable Text";
        pub const FALLBACK: &str = "Segoe UI";
        pub const REGULAR: i32 = 400;
        pub const SEMIBOLD: i32 = 600;
        pub const BOLD: i32 = 700;
        #[derive(Clone, Copy)]
        pub struct Style {
            pub size: i32,
            pub line: i32,
            pub weight: i32,
        }
        impl Style {
            pub const fn weight(self, weight: i32) -> Self {
                Self { weight, ..self }
            }
        }
        pub const CAPTION_2: Style = Style {
            size: 10,
            line: 14,
            weight: REGULAR,
        };
        pub const CAPTION_1: Style = Style {
            size: 12,
            line: 16,
            weight: REGULAR,
        };
        pub const BODY_1: Style = Style {
            size: 14,
            line: 20,
            weight: REGULAR,
        };
        pub const SUBTITLE_2: Style = Style {
            size: 16,
            line: 22,
            weight: SEMIBOLD,
        };
        pub const SUBTITLE_1: Style = Style {
            size: 20,
            line: 26,
            weight: SEMIBOLD,
        };
        pub const TITLE_3: Style = Style {
            size: 24,
            line: 32,
            weight: SEMIBOLD,
        };
    }

    pub mod color {
        pub const fn rgb(hex: u32) -> u32 {
            hex.swap_bytes() >> 8
        }
        pub const BLACK: u32 = rgb(0x000000);
        pub const WHITE: u32 = rgb(0xffffff);
        // RTNC の順序。くぼみ、キャンバス、カード、操作面、ホバー、境界、強調境界、補助文字、本文。
        pub const GREY: [u32; 9] = [
            rgb(0x141414),
            rgb(0x1c1c1c),
            rgb(0x242424),
            rgb(0x2e2e2e),
            rgb(0x3a3a3a),
            rgb(0x4a4a4a),
            rgb(0x686868),
            rgb(0xc1c1c1),
            rgb(0xf5f5f5),
        ];
        pub const BLUE: u32 = rgb(0x75caff);
        pub const DEEP_BLUE: u32 = rgb(0x1b4866);
        pub const GREEN: u32 = rgb(0x64d697);
        pub const YELLOW: u32 = rgb(0xffd86a);
        pub const RED: u32 = rgb(0xff7a83);
        pub const BLUE_HOVER: u32 = rgb(0x24577a);
        pub const BLUE_PRESSED: u32 = rgb(0x12374e);

        pub const LIGHT_GREY: [u32; 9] = [
            rgb(0xededed),
            rgb(0xf5f5f5),
            WHITE,
            rgb(0xf0f0f0),
            rgb(0xe4e4e4),
            rgb(0x767676),
            rgb(0x626262),
            rgb(0x535353),
            rgb(0x191919),
        ];
        pub const LIGHT_BLUE: u32 = rgb(0x004e82);
        pub const LIGHT_TRACK: u32 = rgb(0xbcbcbc);
        pub const LIGHT_SELECTION: [u32; 3] = [rgb(0xd3ebfc), rgb(0xc1e3fc), rgb(0xacd9f7)];
        pub const LIGHT_STATUS: [u32; 3] = [rgb(0x0e572c), rgb(0x754400), rgb(0x98182e)];
    }
}

use global::color::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Surface {
    pub background: u32,
    pub foreground: u32,
    pub border: u32,
}
impl Surface {
    const fn new(background: u32, foreground: u32, border: u32) -> Self {
        Self {
            background,
            foreground,
            border,
        }
    }
}

/// 面の番号は RTNC と共通。選択面の塗りとアクセント線は独立して扱う。
#[derive(Clone, Copy)]
pub struct ThemeTokens {
    pub neutral_background_1: u32,
    pub neutral_background_2: u32,
    pub neutral_background_3: u32,
    pub neutral_background_4: u32,
    pub hover: u32,
    pub border: u32,
    pub strong_border: u32,
    pub neutral_stroke_accessible: u32,
    slider_track: u32,
    pub text: u32,
    pub muted: u32,
    pub disabled: u32,
    pub accent: u32,
    pub selected: Surface,
    selected_hover: u32,
    selected_pressed: u32,
    pub success: Surface,
    pub warning: Surface,
    pub danger: Surface,
    pub info: Surface,
    pub focus_stroke_outer: u32,
    pub focus_stroke_inner: u32,
}

impl ThemeTokens {
    pub fn dark() -> Self {
        Self::palette(true)
    }
    pub fn palette(dark: bool) -> Self {
        let [
            well,
            canvas,
            card,
            control,
            hover,
            border,
            strong_border,
            muted,
            text,
        ] = if dark { GREY } else { LIGHT_GREY };
        let accent = if dark { BLUE } else { LIGHT_BLUE };
        let [selected, selected_hover, selected_pressed] = if dark {
            [DEEP_BLUE, BLUE_HOVER, BLUE_PRESSED]
        } else {
            LIGHT_SELECTION
        };
        let [success, warning, danger] = if dark {
            [GREEN, YELLOW, RED]
        } else {
            LIGHT_STATUS
        };
        let status = |color| Surface::new(well, color, color);
        Self {
            neutral_background_1: card,
            neutral_background_2: canvas,
            neutral_background_3: well,
            neutral_background_4: control,
            hover,
            border,
            strong_border,
            neutral_stroke_accessible: muted,
            slider_track: if dark { border } else { LIGHT_TRACK },
            text,
            muted,
            disabled: muted,
            accent,
            selected: Surface::new(selected, text, accent),
            selected_hover,
            selected_pressed,
            success: status(success),
            warning: status(warning),
            danger: status(danger),
            info: status(accent),
            focus_stroke_outer: accent,
            focus_stroke_inner: well,
        }
    }

    // 高コントラスト時はシステムの選択色と選択文字色を組にして優先する。
    pub fn high_contrast(bg: u32, text: u32, highlight: u32, highlight_text: u32) -> Self {
        let fg = if contrast(bg, text) >= 4.5 {
            text
        } else if contrast(bg, WHITE) > contrast(bg, BLACK) {
            WHITE
        } else {
            BLACK
        };
        let (accent, on_accent) =
            if contrast(bg, highlight) >= 4.5 && contrast(highlight, highlight_text) >= 4.5 {
                (highlight, highlight_text)
            } else {
                (fg, bg)
            };
        let status = Surface::new(bg, fg, fg);
        Self {
            neutral_background_1: bg,
            neutral_background_2: bg,
            neutral_background_3: bg,
            neutral_background_4: bg,
            hover: bg,
            border: fg,
            strong_border: fg,
            neutral_stroke_accessible: fg,
            slider_track: bg,
            text: fg,
            muted: fg,
            disabled: fg,
            accent,
            selected: Surface::new(accent, on_accent, accent),
            selected_hover: accent,
            selected_pressed: accent,
            success: status,
            warning: status,
            danger: status,
            info: status,
            focus_stroke_outer: fg,
            focus_stroke_inner: bg,
        }
    }
}

fn contrast(a: u32, b: u32) -> f64 {
    let luminance = |color: u32| {
        let channel = |shift: u32| {
            let v = f64::from((color >> shift) & 255) / 255.;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(0) + 0.7152 * channel(8) + 0.0722 * channel(16)
    };
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

pub mod component {
    use super::{
        Surface, ThemeTokens,
        global::{radius, space as sp, typography as ty},
    };
    pub const CONTROL: i32 = sp::XXXL;
    pub const CONTROL_RADIUS: i32 = radius::MEDIUM;
    pub const CARD_RADIUS: i32 = radius::LARGE;
    pub const CARD_PADDING: i32 = sp::M;
    pub const ITEM_GAP: i32 = sp::S;
    pub const DOCK_X: i32 = sp::M;
    pub const DOCK_Y: i32 = sp::S;
    pub const DOCK_HEIGHT: i32 = CONTROL + 2 * DOCK_Y;
    pub const CHECK_SIZE: i32 = sp::L;
    pub const CHECK_LABEL: i32 = CHECK_SIZE + sp::S_NUDGE;
    pub const CHECK_INSET: i32 = sp::XXS;
    pub const SCROLL_ARROW: ty::Style = ty::CAPTION_2;
    pub const TAB_INSET: i32 = sp::NONE;
    pub const THUMB: i32 = sp::L;
    pub const TRACK: i32 = sp::XS;
    pub const ROW: i32 = CONTROL;
    pub const TAB_HEIGHT: i32 = CONTROL;
    pub const TAB_GAP: i32 = sp::XS;
    pub const TAB_WIDTHS: [i32; 3] = [160, 160, 192];
    pub const BUTTON_PADDING: i32 = sp::XS;
    pub const INPUT_PADDING: i32 = sp::S;
    pub const BADGE_X: i32 = sp::S;
    pub const BADGE_Y: i32 = sp::XS;
    pub const BADGE_HEIGHT: i32 = ty::CAPTION_1.line + 2 * BADGE_Y;
    pub const STATUS_RADIUS: i32 = radius::pill(BADGE_HEIGHT);
    pub const TOOLTIP_PAD: i32 = sp::M_NUDGE;
    pub const TOOLTIP_GAP: i32 = sp::XS;
    pub const TOOLTIP_EDGE: i32 = sp::M;
    pub const HUD_RADIUS: i32 = radius::XLARGE;
    pub const HUD_WIDTH: i32 = 520;
    pub const HUD_LINE: i32 = sp::XXL;
    pub const HUD_HEIGHT: i32 = 2 * (HUD_LINE + sp::S);
    pub const HUD_PAD: i32 = sp::M;
    pub const HUD_OPACITY: u8 = 224;
    pub const HEADING: ty::Style = ty::SUBTITLE_2;
    pub const TITLE: ty::Style = ty::SUBTITLE_1.weight(ty::BOLD);
    pub const HEADER: ty::Style = ty::CAPTION_1.weight(ty::SEMIBOLD);

    pub mod dialog {
        use super::{CONTROL, sp, ty};
        pub const WIDTH: i32 = 496;
        pub const PAD: i32 = sp::XXL;
        pub const BODY_WIDTH: i32 = WIDTH - 2 * PAD;
        pub const HEADER_Y: i32 = sp::XL;
        pub const BODY_Y: i32 = HEADER_Y + ty::TITLE_3.line + sp::S;
        pub const BUTTON_GAP: i32 = sp::S;
        pub const FOOTER_GAP: i32 = sp::L;
        pub const CHECK_Y: i32 = BODY_Y + ty::BODY_1.line + sp::M;
        pub const CLOSE_Y: i32 = CHECK_Y + CONTROL + super::CARD_PADDING + FOOTER_GAP;
        pub const CLOSE_HEIGHT: i32 = CLOSE_Y + CONTROL + super::DOCK_Y;
        pub const VALUE_Y: i32 = BODY_Y + ty::BODY_1.line * 3;
        pub const SLIDER_Y: i32 = VALUE_Y + CONTROL;
        pub const LEVEL_Y: i32 = SLIDER_Y + CONTROL + super::CARD_PADDING + FOOTER_GAP;
        pub const STATUS_Y: i32 = LEVEL_Y + CONTROL + sp::S;
        pub const LEVEL_HEIGHT: i32 = STATUS_Y + sp::XXL + super::DOCK_Y;
        pub const GUIDE_W: i32 = 448;
        // チュートリアルに限定した配色。通常の設定画面には適用しない。
        use crate::design_tokens::global::color::rgb;
        pub const INK: u32 = rgb(0x17112f);
        pub const HEADLINE: u32 = rgb(0x30205b);
        pub const GLOW: u32 = rgb(0x6643ba);
        pub const GOLD: u32 = rgb(0xffce43);
        pub const LIGHT_GOLD: u32 = rgb(0xfff4ae);
        pub const CRIMSON: u32 = rgb(0xa6093c);
        pub const RAY: u32 = rgb(0x622383);
        pub const SPECTRUM: [u32; 7] = [
            rgb(0xff307a),
            rgb(0xff8433),
            GOLD,
            rgb(0x58ff95),
            rgb(0x1edcff),
            rgb(0x876bff),
            rgb(0xff48ea),
        ];
        pub const NEON: [u32; 6] = [
            rgb(0x51f6ff),
            rgb(0xa1ff7a),
            rgb(0xffdc60),
            rgb(0xff90d8),
            rgb(0xc2a3ff),
            rgb(0x64f9ce),
        ];
        pub const GUIDE_Y: i32 = BODY_Y + ty::BODY_1.line * 8 + FOOTER_GAP;
        pub const GUIDE_H: i32 = GUIDE_Y + CONTROL + super::DOCK_Y;
        pub const TAIL: i32 = sp::M;
    }

    #[derive(Clone, Copy)]
    pub enum Button {
        Primary,
        Secondary,
        Subtle,
        Danger,
        Toggle(bool),
    }
    impl ThemeTokens {
        pub fn card(self) -> Surface {
            Surface::new(self.neutral_background_1, self.text, self.border)
        }
        pub fn well(self) -> Surface {
            Surface::new(self.neutral_background_3, self.text, self.border)
        }
        pub fn input(self, active: bool, hover: bool) -> Surface {
            let border = if active {
                self.accent
            } else if hover {
                self.strong_border
            } else {
                self.border
            };
            Surface {
                border,
                ..self.well()
            }
        }
        pub fn tooltip(self) -> Surface {
            self.well()
        }
        pub fn banner(self, error: bool) -> Surface {
            if error { self.danger } else { self.warning }
        }
        pub fn hud(self) -> Surface {
            self.well()
        }
        pub fn header(self) -> Surface {
            Surface::new(self.neutral_background_4, self.text, self.border)
        }
        pub fn row(self, selected: bool, hover: bool) -> Surface {
            if selected {
                self.selected
            } else if hover {
                Surface::new(self.hover, self.text, self.strong_border)
            } else {
                self.well()
            }
        }
        pub fn tab(self, selected: bool, hover: bool) -> Surface {
            if selected {
                self.selected
            } else if hover {
                Surface::new(self.hover, self.text, self.strong_border)
            } else {
                Surface::new(self.neutral_background_4, self.muted, self.border)
            }
        }
        pub fn checkbox(self, on: bool, enabled: bool) -> Surface {
            if on && enabled {
                self.selected
            } else {
                Surface::new(
                    self.neutral_background_3,
                    if enabled { self.text } else { self.disabled },
                    self.neutral_stroke_accessible,
                )
            }
        }
        pub fn slider(self, enabled: bool) -> Surface {
            // 背景はレール、前景は進捗とつまみ、縁はつまみの輪郭。
            Surface::new(
                self.slider_track,
                if enabled { self.accent } else { self.disabled },
                self.neutral_background_3,
            )
        }
        pub fn button(self, kind: Button, enabled: bool, hover: bool, pressed: bool) -> Surface {
            if !enabled {
                return Surface::new(self.neutral_background_1, self.disabled, self.border);
            }
            match kind {
                Button::Primary | Button::Toggle(true) => {
                    let background = if pressed {
                        self.selected_pressed
                    } else if hover {
                        self.selected_hover
                    } else {
                        self.selected.background
                    };
                    Surface {
                        background,
                        ..self.selected
                    }
                }
                Button::Danger => {
                    let background = if pressed {
                        self.neutral_background_4
                    } else if hover {
                        self.hover
                    } else {
                        self.danger.background
                    };
                    Surface {
                        background,
                        ..self.danger
                    }
                }
                _ if pressed => self.selected,
                _ if hover => Surface::new(self.hover, self.text, self.strong_border),
                Button::Subtle => self.card(),
                Button::Secondary | Button::Toggle(false) => {
                    Surface::new(self.neutral_background_4, self.text, self.border)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        component::Button,
        global::{space as sp, typography as ty},
        *,
    };

    #[test]
    fn spacing_ramp_has_only_fluent_nudges() {
        let ramp = [
            sp::NONE,
            sp::XXS,
            sp::XS,
            sp::S_NUDGE,
            sp::S,
            sp::M_NUDGE,
            sp::M,
            sp::L,
            sp::XL,
            sp::XXL,
            sp::XXXL,
        ];
        assert_eq!(ramp, [0, 2, 4, 6, 8, 10, 12, 16, 20, 24, 32]);
        for value in ramp {
            assert!(value % 4 == 0 || matches!(value, 2 | 6 | 10));
        }
    }

    #[test]
    fn typography_increases_in_size_and_line_height() {
        let ramp = [
            ty::CAPTION_2,
            ty::CAPTION_1,
            ty::BODY_1,
            ty::SUBTITLE_2,
            ty::SUBTITLE_1,
            ty::TITLE_3,
        ];
        assert_eq!(
            ramp.map(|s| (s.size, s.line)),
            [(10, 14), (12, 16), (14, 20), (16, 22), (20, 26), (24, 32)]
        );
        for pair in ramp.windows(2) {
            assert!(pair[0].size < pair[1].size && pair[0].line < pair[1].line);
        }
    }

    #[test]
    fn colorref_uses_red_in_low_byte() {
        assert_eq!(rgb(0x123456), 0x563412);
        assert_eq!(contrast(BLACK, WHITE), 21.);
        assert!(contrast(rgb(0x00ff00), BLACK) > contrast(rgb(0xff0000), BLACK));
        assert!(contrast(rgb(0xff0000), BLACK) > contrast(rgb(0x0000ff), BLACK));
    }

    fn minimum(a: u32, b: u32, ratio: f64) {
        let actual = contrast(a, b);
        assert!(
            actual >= ratio,
            "COLORREF {a:06x} / {b:06x} = {actual:.3} < {ratio}"
        );
    }

    #[test]
    fn rtnc_dark_palette_and_surfaces_are_exact() {
        let t = ThemeTokens::dark();
        let neutral = [
            t.neutral_background_3,
            t.neutral_background_2,
            t.neutral_background_1,
            t.neutral_background_4,
            t.hover,
            t.border,
            t.strong_border,
            t.muted,
            t.text,
        ];
        assert_eq!(
            neutral,
            [20, 28, 36, 46, 58, 74, 104, 193, 245].map(|v| v * 0x010101)
        );
        assert_eq!(
            [
                t.accent,
                t.selected.background,
                t.success.foreground,
                t.warning.foreground,
                t.danger.foreground,
                t.info.foreground
            ],
            [0x75caff, 0x1b4866, 0x64d697, 0xffd86a, 0xff7a83, 0x75caff].map(rgb)
        );
        assert_eq!(
            t.card(),
            Surface::new(rgb(0x242424), rgb(0xf5f5f5), rgb(0x4a4a4a))
        );
        assert_eq!(t.well(), Surface::new(rgb(0x141414), t.text, t.border));
        assert_eq!(t.input(false, false), t.well());
        assert_eq!(t.input(false, true).border, t.strong_border);
        assert_eq!(t.row(false, false), t.well());
        assert_eq!(
            t.slider(true),
            Surface::new(t.border, t.accent, t.neutral_background_3)
        );
        for badge in [t.success, t.warning, t.danger, t.info] {
            assert_eq!(badge.background, t.neutral_background_3);
        }
        assert_eq!(
            t.button(Button::Secondary, true, false, false),
            Surface::new(rgb(0x2e2e2e), t.text, t.border)
        );
        assert_eq!(
            t.button(Button::Secondary, true, true, false),
            Surface::new(rgb(0x3a3a3a), t.text, t.strong_border)
        );
        for s in [
            t.button(Button::Secondary, true, true, true),
            t.button(Button::Primary, true, false, false),
            t.button(Button::Toggle(true), true, false, false),
            t.tab(true, false),
            t.row(true, false),
            t.checkbox(true, true),
        ] {
            assert_eq!(s, Surface::new(rgb(0x1b4866), rgb(0xf5f5f5), rgb(0x75caff)));
        }
        let hover = t.button(Button::Primary, true, true, false);
        let pressed = t.button(Button::Primary, true, true, true);
        assert_ne!(hover, pressed);
        assert_ne!(t.selected, hover);
        assert_ne!(t.selected, pressed);
    }

    #[test]
    fn guide_palette_is_readable() {
        use component::dialog::*;
        for bg in [RAY, GLOW, CRIMSON] {
            assert!(contrast(WHITE, bg) >= 4.5);
        }
        assert!(contrast(LIGHT_GOLD, CRIMSON) >= 4.5);
        assert!(contrast(INK, GOLD) >= 4.5);
        for color in NEON.into_iter().chain([WHITE]) {
            for bg in [INK, HEADLINE] {
                assert!(contrast(color, bg) >= 4.5);
            }
        }
    }

    #[test]
    fn wcag_aa_for_all_aliases_and_component_states() {
        for t in [
            ThemeTokens::dark(),
            ThemeTokens::palette(false),
            ThemeTokens::high_contrast(BLACK, WHITE, rgb(0xffff00), BLACK),
            ThemeTokens::high_contrast(WHITE, BLACK, rgb(0x000080), WHITE),
            ThemeTokens::high_contrast(rgb(0x777777), rgb(0x787878), rgb(0x777777), BLACK),
            crate::accessibility::theme(),
        ] {
            let canvas = t.neutral_background_2;
            let card = t.card().background;
            let well = t.well().background;
            for bg in [canvas, card, well, t.neutral_background_4, t.hover] {
                for fg in [t.text, t.muted, t.disabled, t.accent] {
                    minimum(fg, bg, 4.5);
                }
                for line in [t.neutral_stroke_accessible, t.focus_stroke_outer] {
                    minimum(line, bg, 3.);
                }
            }
            minimum(t.focus_stroke_outer, t.focus_stroke_inner, 3.);
            // RTNC の細い装飾枠と、操作や選択の識別に必要な線を区別する。
            let check = |s: Surface| {
                minimum(s.foreground, s.background, 4.5);
                let focus = contrast(s.background, t.focus_stroke_outer)
                    .max(contrast(s.background, t.focus_stroke_inner));
                assert!(focus >= 3.);
            };
            for s in [
                t.card(),
                t.well(),
                t.header(),
                t.hud(),
                t.tooltip(),
                t.input(false, false),
                t.input(false, true),
            ] {
                check(s);
            }
            for s in [
                t.success,
                t.warning,
                t.danger,
                t.info,
                t.banner(true),
                t.banner(false),
            ] {
                check(s);
                minimum(s.foreground, card, 4.5);
                for bg in [well, canvas, card] {
                    minimum(s.border, bg, 3.);
                }
            }
            minimum(t.input(true, false).border, well, 3.);
            minimum(t.input(true, false).border, card, 3.);
            minimum(t.strong_border, well, 3.);
            for enabled in [false, true] {
                let slider = t.slider(enabled);
                minimum(slider.foreground, card, 3.);
                minimum(slider.foreground, slider.background, 3.);
                minimum(slider.foreground, slider.border, 3.);
                for state in [false, true] {
                    let checkbox = t.checkbox(state, enabled);
                    check(checkbox);
                    minimum(checkbox.border, card, 3.);
                    for hover in [false, true] {
                        for s in [t.tab(state, hover), t.row(state, hover)] {
                            check(s);
                            if state {
                                minimum(s.border, well, 3.);
                                minimum(s.border, card, 3.);
                                if s.border != s.background {
                                    minimum(s.border, s.background, 3.);
                                }
                            }
                        }
                        for kind in [
                            Button::Primary,
                            Button::Secondary,
                            Button::Subtle,
                            Button::Danger,
                            Button::Toggle(true),
                            Button::Toggle(false),
                        ] {
                            let s = t.button(kind, enabled, hover, state);
                            check(s);
                            if enabled
                                && (state
                                    || matches!(
                                        kind,
                                        Button::Primary | Button::Toggle(true) | Button::Danger
                                    ))
                            {
                                minimum(s.border, card, 3.);
                                minimum(s.border, well, 3.);
                            }
                        }
                    }
                }
            }
        }
    }
}
