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
        pub const NEUTRAL_DARK: [u32; 12] = [
            rgb(0x18191b),
            rgb(0x222326),
            rgb(0x2b2d31),
            rgb(0x35373b),
            rgb(0x303236),
            rgb(0xfafafa),
            rgb(0xe5e5e5),
            rgb(0xd6d6d6),
            rgb(0xc9c9c9),
            rgb(0xb7b7b7),
            rgb(0x929497),
            rgb(0x87898c),
        ];
        pub const NEUTRAL_LIGHT: [u32; 12] = [
            rgb(0xf5f5f5),
            WHITE,
            rgb(0xf0f0f0),
            rgb(0xe8e8e8),
            rgb(0xe0e0e0),
            rgb(0x1a1a1a),
            rgb(0x303030),
            rgb(0x424242),
            rgb(0x515151),
            rgb(0x5b5b5b),
            rgb(0x727272),
            rgb(0x787878),
        ];
        pub const BRAND_DARK: [u32; 4] =
            [rgb(0x75bfff), rgb(0x98d2ff), rgb(0x57a8ec), rgb(0x83caff)];
        pub const BRAND_LIGHT: [u32; 4] =
            [rgb(0x005a9e), rgb(0x004e8c), rgb(0x003f73), rgb(0x004578)];
        pub const GREEN: [u32; 4] = [rgb(0x9be5ad), rgb(0x133722), rgb(0x0e572c), rgb(0xe1f5e5)];
        pub const AMBER: [u32; 4] = [rgb(0xffd581), rgb(0x402e0c), rgb(0x754400), rgb(0xfff3d6)];
        pub const RED: [u32; 4] = [rgb(0xffb4b4), rgb(0x472128), rgb(0x98182e), rgb(0xffeaee)];
        pub const BLUE: [u32; 4] = [rgb(0x9ed6ff), rgb(0x123652), rgb(0x004e8c), rgb(0xe2f2ff)];
    }
}

use global::color::*;

#[derive(Clone, Copy, Debug)]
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
#[derive(Clone, Copy)]
pub struct States {
    pub rest: u32,
    pub hover: u32,
    pub pressed: u32,
    pub selected: u32,
}
impl States {
    fn new([rest, hover, pressed, selected]: [u32; 4]) -> Self {
        Self {
            rest,
            hover,
            pressed,
            selected,
        }
    }
    pub fn fill(self, hover: bool, pressed: bool, selected: bool) -> u32 {
        if pressed {
            self.pressed
        } else if selected {
            self.selected
        } else if hover {
            self.hover
        } else {
            self.rest
        }
    }
}
#[derive(Clone, Copy)]
pub struct ThemeTokens {
    pub neutral_background_1: u32,
    pub neutral_background_2: u32,
    pub neutral_background_3: u32,
    pub neutral_fill: States,
    pub neutral_foreground_1: u32,
    pub neutral_foreground_2: u32,
    pub neutral_foreground_3: u32,
    pub neutral_foreground_4: u32,
    pub disabled: u32,
    pub neutral_stroke_1: u32,
    pub neutral_stroke_2: u32,
    pub neutral_stroke_accessible: u32,
    pub brand: States,
    pub on_brand: u32,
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
    pub fn light() -> Self {
        Self::palette(false)
    }
    fn palette(dark: bool) -> Self {
        let [
            canvas,
            card,
            well,
            hover,
            pressed,
            fg1,
            fg2,
            fg3,
            fg4,
            disabled,
            stroke1,
            stroke2,
        ] = if dark { NEUTRAL_DARK } else { NEUTRAL_LIGHT };
        let brand = States::new(if dark { BRAND_DARK } else { BRAND_LIGHT });
        let status = |[light, on_dark, deep, on_light]: [u32; 4]| {
            if dark {
                Surface::new(on_dark, light, light)
            } else {
                Surface::new(on_light, deep, deep)
            }
        };
        Self {
            neutral_background_1: canvas,
            neutral_background_2: card,
            neutral_background_3: well,
            neutral_fill: States::new([well, hover, pressed, brand.selected]),
            neutral_foreground_1: fg1,
            neutral_foreground_2: fg2,
            neutral_foreground_3: fg3,
            neutral_foreground_4: fg4,
            disabled,
            neutral_stroke_1: stroke1,
            neutral_stroke_2: stroke2,
            neutral_stroke_accessible: fg4,
            brand,
            on_brand: if dark { BLACK } else { WHITE },
            success: status(GREEN),
            warning: status(AMBER),
            danger: status(RED),
            info: status(BLUE),
            focus_stroke_outer: if dark { WHITE } else { BLACK },
            focus_stroke_inner: if dark { BLACK } else { WHITE },
        }
    }

    // 利用者がカスタマイズしたシステム色でも、文字と選択範囲を識別できる組を使う。
    pub fn high_contrast(bg: u32, text: u32, highlight: u32, highlight_text: u32) -> Self {
        let fallback = if contrast(bg, WHITE) > contrast(bg, BLACK) {
            Self::dark()
        } else {
            Self::light()
        };
        let fg = if contrast(bg, text) >= 4.5 {
            text
        } else {
            fallback.focus_stroke_outer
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
            neutral_fill: States::new([bg, bg, bg, accent]),
            neutral_foreground_1: fg,
            neutral_foreground_2: fg,
            neutral_foreground_3: fg,
            neutral_foreground_4: fg,
            disabled: fg,
            neutral_stroke_1: fg,
            neutral_stroke_2: fg,
            neutral_stroke_accessible: fg,
            brand: States::new([accent; 4]),
            on_brand: on_accent,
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
    pub const CHECK_SIZE: i32 = sp::L;
    pub const CHECK_LABEL: i32 = CHECK_SIZE + sp::S_NUDGE;
    pub const CHECK_INSET: i32 = sp::XXS;
    pub const SCROLL_ARROW: ty::Style = ty::CAPTION_2;
    pub const TAB_INSET: i32 = sp::NONE;
    pub const THUMB: i32 = sp::L;
    pub const TRACK: i32 = sp::XS;
    pub const ROW: i32 = CONTROL;
    pub const TAB_HEIGHT: i32 = CONTROL + sp::XS;
    pub const TAB_WIDTHS: [i32; 3] = [160, 160, 192];
    pub const BUTTON_PADDING: i32 = sp::XS;
    pub const INPUT_PADDING: i32 = sp::S;
    pub const STATUS_RADIUS: i32 = radius::pill(CONTROL);
    pub const STATUS_WIDTH: i32 = 240;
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
        pub const CLOSE_Y: i32 = CHECK_Y + CONTROL + FOOTER_GAP;
        pub const CLOSE_HEIGHT: i32 = CLOSE_Y + CONTROL + PAD;
        pub const VALUE_Y: i32 = BODY_Y + ty::BODY_1.line * 3;
        pub const SLIDER_Y: i32 = VALUE_Y + CONTROL;
        pub const LEVEL_Y: i32 = SLIDER_Y + CONTROL + FOOTER_GAP;
        pub const STATUS_Y: i32 = LEVEL_Y + CONTROL + sp::S;
        pub const LEVEL_HEIGHT: i32 = STATUS_Y + CONTROL + sp::L;
        pub const GUIDE_W: i32 = 448;
        pub const GUIDE_Y: i32 = BODY_Y + ty::BODY_1.line * 8 + FOOTER_GAP;
        pub const GUIDE_H: i32 = GUIDE_Y + CONTROL + sp::L;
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
            Surface::new(
                self.neutral_background_2,
                self.neutral_foreground_1,
                self.neutral_stroke_2,
            )
        }
        // 入力欄とコンボボックスの共通枠。キー入力待ちではアクセント色を使う。
        pub fn input(self, active: bool) -> Surface {
            Surface::new(
                self.neutral_background_3,
                self.neutral_foreground_1,
                if active {
                    self.brand.rest
                } else {
                    self.neutral_stroke_accessible
                },
            )
        }
        pub fn tooltip(self) -> Surface {
            self.input(false)
        }
        pub fn banner(self, error: bool) -> Surface {
            if error { self.danger } else { self.warning }
        }
        pub fn hud(self) -> Surface {
            self.card()
        }
        pub fn header(self) -> Surface {
            Surface::new(
                self.neutral_background_3,
                self.neutral_foreground_2,
                self.neutral_stroke_2,
            )
        }
        pub fn row(self, selected: bool, hover: bool) -> Surface {
            if selected {
                self.accent(self.neutral_fill.selected)
            } else {
                Surface::new(
                    if hover {
                        self.neutral_fill.hover
                    } else {
                        self.neutral_background_1
                    },
                    self.neutral_foreground_1,
                    self.neutral_stroke_2,
                )
            }
        }
        pub fn tab(self, selected: bool, hover: bool) -> Surface {
            if selected {
                Surface::new(
                    self.neutral_background_2,
                    self.brand.selected,
                    self.brand.selected,
                )
            } else {
                Surface::new(
                    if hover {
                        self.neutral_fill.hover
                    } else {
                        self.neutral_background_1
                    },
                    self.neutral_foreground_3,
                    self.neutral_stroke_2,
                )
            }
        }
        fn accent(self, bg: u32) -> Surface {
            Surface::new(bg, self.on_brand, bg)
        }
        pub fn checkbox(self, on: bool, enabled: bool) -> Surface {
            if !enabled && on {
                Surface::new(self.disabled, self.neutral_background_1, self.disabled)
            } else if on {
                self.accent(self.brand.selected)
            } else {
                self.input(false)
            }
        }
        pub fn slider(self, enabled: bool) -> u32 {
            if enabled {
                self.brand.rest
            } else {
                self.disabled
            }
        }
        pub fn button(self, kind: Button, enabled: bool, hover: bool, pressed: bool) -> Surface {
            if !enabled {
                return Surface::new(
                    self.neutral_background_2,
                    self.disabled,
                    self.neutral_stroke_2,
                );
            }
            let fill = self.neutral_fill.fill(hover, pressed, false);
            match kind {
                Button::Primary => self.accent(self.brand.fill(hover, pressed, false)),
                Button::Toggle(true) => self.accent(if hover || pressed {
                    self.brand.fill(hover, pressed, false)
                } else {
                    self.brand.selected
                }),
                Button::Secondary | Button::Toggle(false) => {
                    Surface::new(fill, self.neutral_foreground_1, self.neutral_stroke_1)
                }
                Button::Subtle => Surface::new(
                    if hover || pressed {
                        fill
                    } else {
                        self.neutral_background_2
                    },
                    self.neutral_foreground_2,
                    self.neutral_stroke_2,
                ),
                Button::Danger => {
                    if pressed {
                        Surface::new(
                            self.danger.foreground,
                            self.danger.background,
                            self.danger.border,
                        )
                    } else if hover {
                        Surface {
                            background: fill,
                            ..self.danger
                        }
                    } else {
                        self.danger
                    }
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
    fn wcag_aa_for_all_aliases_and_component_states() {
        for t in [
            ThemeTokens::dark(),
            ThemeTokens::light(),
            ThemeTokens::high_contrast(BLACK, WHITE, rgb(0xffff00), BLACK),
            ThemeTokens::high_contrast(WHITE, BLACK, rgb(0x000080), WHITE),
            ThemeTokens::high_contrast(rgb(0x777777), rgb(0x787878), rgb(0x777777), BLACK),
            crate::accessibility::theme(),
        ] {
            let canvas = t.neutral_background_1;
            let card = t.neutral_background_2;
            let well = t.neutral_background_3;
            for bg in [
                canvas,
                card,
                well,
                t.neutral_fill.hover,
                t.neutral_fill.pressed,
            ] {
                for fg in [
                    t.neutral_foreground_1,
                    t.neutral_foreground_2,
                    t.neutral_foreground_3,
                    t.neutral_foreground_4,
                    t.disabled,
                ] {
                    minimum(fg, bg, 4.5);
                }
                for border in [
                    t.neutral_stroke_1,
                    t.neutral_stroke_2,
                    t.neutral_stroke_accessible,
                    t.focus_stroke_outer,
                ] {
                    minimum(border, bg, 3.);
                }
            }
            minimum(t.focus_stroke_outer, t.focus_stroke_inner, 3.);
            for bg in [
                t.brand.rest,
                t.brand.hover,
                t.brand.pressed,
                t.brand.selected,
            ] {
                minimum(t.on_brand, bg, 4.5);
                minimum(bg, card, 3.);
                minimum(bg, t.focus_stroke_inner, 3.);
            }
            for s in [t.success, t.warning, t.danger, t.info] {
                minimum(s.foreground, s.background, 4.5);
                minimum(s.foreground, card, 4.5);
                for bg in [s.background, canvas, card] {
                    minimum(s.border, bg, 3.);
                }
            }
            for s in [
                t.card(),
                t.header(),
                t.hud(),
                t.tooltip(),
                t.input(true),
                t.input(false),
                t.banner(true),
                t.banner(false),
            ] {
                minimum(s.foreground, s.background, 4.5);
                minimum(s.border, s.background, 3.);
                minimum(s.border, canvas, 3.);
            }
            for a in [false, true] {
                minimum(t.slider(a), card, 3.);
                for b in [false, true] {
                    for s in [t.tab(a, b), t.row(a, b), t.checkbox(a, b)] {
                        minimum(s.foreground, s.background, 4.5);
                        minimum(s.border, card, 3.);
                    }
                    for enabled in [false, true] {
                        for kind in [
                            Button::Primary,
                            Button::Secondary,
                            Button::Subtle,
                            Button::Danger,
                            Button::Toggle(true),
                            Button::Toggle(false),
                        ] {
                            let s = t.button(kind, enabled, a, b);
                            minimum(s.foreground, s.background, 4.5);
                            minimum(s.border, card, 3.);
                            assert!(
                                contrast(s.background, t.focus_stroke_inner)
                                    .max(contrast(s.background, t.focus_stroke_outer))
                                    >= 3.
                            );
                        }
                    }
                }
            }
        }
    }
}
