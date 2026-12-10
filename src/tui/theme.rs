use ratatui::style::{Color, Modifier, Style};

/// Built-in high-readability CLI themes for `chtsht` (cycle live with `T`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeKind {
    TokyoNight,
    CatppuccinMocha,
    GruvboxDark,
    Nord,
}

impl ThemeKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::TokyoNight => "Tokyo Night",
            Self::CatppuccinMocha => "Catppuccin",
            Self::GruvboxDark => "Gruvbox",
            Self::Nord => "Nord",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::TokyoNight => "tokyo-night",
            Self::CatppuccinMocha => "catppuccin",
            Self::GruvboxDark => "gruvbox",
            Self::Nord => "nord",
        }
    }

    pub fn from_id(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "catppuccin" | "catppuccin-mocha" | "mocha" => Self::CatppuccinMocha,
            "gruvbox" | "gruvbox-dark" => Self::GruvboxDark,
            "nord" => Self::Nord,
            _ => Self::TokyoNight,
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::TokyoNight => Self::CatppuccinMocha,
            Self::CatppuccinMocha => Self::GruvboxDark,
            Self::GruvboxDark => Self::Nord,
            Self::Nord => Self::TokyoNight,
        }
    }

    pub fn palette(self) -> ThemePalette {
        match self {
            // Tokyo Night: crisp soft-white prose, gentle sky blue, sage green, warm amber
            Self::TokyoNight => ThemePalette {
                kind: self,
                accent: Color::Rgb(122, 162, 247),      // #7aa2f7 Soft Sky Blue
                secondary: Color::Rgb(187, 154, 247),   // #bb9af7 Gentle Lavender
                success: Color::Rgb(158, 206, 106),     // #9ece6a Sage Green
                warning: Color::Rgb(224, 175, 104),     // #e0af68 Warm Amber
                danger: Color::Rgb(247, 118, 142),      // #f7768e Soft Rose
                text: Color::Rgb(192, 202, 245),        // #c0caf5 Crisp Soft White
                muted: Color::Rgb(120, 130, 164),       // #7882a4 Calm Steel
                border: Color::Rgb(65, 72, 104),        // #414868 Subtle Slate
                highlight_bg: Color::Rgb(41, 46, 66),   // #292e42 Selection Bar
                code_bg: Color::Rgb(26, 27, 38),        // #1a1b26 Code Surface
                inline_code_fg: Color::Rgb(115, 218, 202), // #73daca Soft Teal
                modal_bg: Color::Rgb(22, 22, 30),       // #16161e Modal Surface
                status_bg: Color::Rgb(31, 35, 53),      // #1f2335 Status Bar
                syntect_theme: "base16-ocean.dark",
            },
            // Catppuccin Mocha: cozy pastel dark palette built for long reading sessions
            Self::CatppuccinMocha => ThemePalette {
                kind: self,
                accent: Color::Rgb(137, 180, 250),      // #89b4fa Blue
                secondary: Color::Rgb(203, 166, 247),   // #cba6f7 Mauve
                success: Color::Rgb(166, 227, 161),     // #a6e3a1 Green
                warning: Color::Rgb(249, 226, 175),     // #f9e2af Yellow
                danger: Color::Rgb(243, 139, 168),      // #f38ba8 Red
                text: Color::Rgb(205, 214, 244),        // #cdd6f4 Text
                muted: Color::Rgb(147, 153, 178),       // #9399b2 Overlay2
                border: Color::Rgb(88, 91, 112),        // #585b70 Surface2
                highlight_bg: Color::Rgb(49, 50, 68),   // #313244 Surface0
                code_bg: Color::Rgb(24, 24, 37),        // #181825 Mantle
                inline_code_fg: Color::Rgb(148, 226, 213), // #94e2d5 Teal
                modal_bg: Color::Rgb(30, 30, 46),       // #1e1e2e Base
                status_bg: Color::Rgb(24, 24, 37),      // #181825 Mantle
                syntect_theme: "base16-mocha.dark",
            },
            // Gruvbox Dark: warm retro high-contrast readability
            Self::GruvboxDark => ThemePalette {
                kind: self,
                accent: Color::Rgb(131, 165, 152),      // #83a598 Bright Aqua
                secondary: Color::Rgb(211, 134, 155),   // #d3869b Bright Purple
                success: Color::Rgb(184, 187, 38),      // #b8bb26 Bright Green
                warning: Color::Rgb(250, 189, 47),      // #fabd2f Bright Yellow
                danger: Color::Rgb(251, 73, 52),        // #fb4934 Bright Red
                text: Color::Rgb(235, 219, 178),        // #ebdbb2 Cream FG
                muted: Color::Rgb(168, 153, 132),       // #a89984 Warm Gray
                border: Color::Rgb(102, 92, 84),        // #665c54 BG3
                highlight_bg: Color::Rgb(60, 56, 54),   // #3c3836 BG1
                code_bg: Color::Rgb(29, 32, 33),        // #1d2021 Hard Dark BG
                inline_code_fg: Color::Rgb(142, 192, 124), // #8ec07c Aqua
                modal_bg: Color::Rgb(40, 40, 40),       // #282828 BG0
                status_bg: Color::Rgb(50, 48, 47),      // #32302f Soft BG
                syntect_theme: "base16-eighties.dark",
            },
            // Nord: calm arctic palette with clean minimal contrast
            Self::Nord => ThemePalette {
                kind: self,
                accent: Color::Rgb(136, 192, 208),      // #88c0d0 Frost Cyan
                secondary: Color::Rgb(180, 142, 173),   // #b48ead Aurora Purple
                success: Color::Rgb(163, 190, 140),     // #a3be8c Aurora Green
                warning: Color::Rgb(235, 203, 139),     // #ebcb8b Aurora Yellow
                danger: Color::Rgb(191, 97, 106),       // #bf616a Aurora Red
                text: Color::Rgb(236, 239, 244),        // #eceff4 Snow Storm
                muted: Color::Rgb(143, 156, 178),       // #8f9cb2 Muted Frost
                border: Color::Rgb(76, 86, 106),        // #4c566a Polar Night 3
                highlight_bg: Color::Rgb(59, 66, 82),   // #3b4252 Polar Night 1
                code_bg: Color::Rgb(36, 41, 51),        // #242933 Deep Polar
                inline_code_fg: Color::Rgb(143, 188, 187), // #8fbcbb Frost Mint
                modal_bg: Color::Rgb(46, 52, 64),       // #2e3440 Polar Night 0
                status_bg: Color::Rgb(46, 52, 64),      // #2e3440 Polar Night 0
                syntect_theme: "base16-ocean.dark",
            },
        }
    }
}

/// Active semantic terminal color palette for `chtsht`.
#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub kind: ThemeKind,
    pub accent: Color,
    pub secondary: Color,
    pub success: Color,
    pub warning: Color,
    pub danger: Color,
    pub text: Color,
    pub muted: Color,
    pub border: Color,
    pub highlight_bg: Color,
    pub code_bg: Color,
    pub inline_code_fg: Color,
    pub modal_bg: Color,
    pub status_bg: Color,
    pub syntect_theme: &'static str,
}

impl Default for ThemePalette {
    fn default() -> Self {
        ThemeKind::TokyoNight.palette()
    }
}

impl ThemePalette {
    pub fn border_style(&self, focused: bool) -> Style {
        if focused {
            Style::default()
                .fg(self.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(self.border)
        }
    }

    pub fn title_style(&self, focused: bool) -> Style {
        if focused {
            Style::default()
                .fg(self.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(self.muted)
        }
    }

    pub fn selected_row(&self) -> Style {
        Style::default()
            .bg(self.highlight_bg)
            .fg(self.text)
            .add_modifier(Modifier::BOLD)
    }

    pub fn key_badge(&self) -> Style {
        Style::default()
            .fg(self.accent)
            .add_modifier(Modifier::BOLD)
    }

    pub fn muted_style(&self) -> Style {
        Style::default().fg(self.muted)
    }

    pub fn heading(&self, level: u8) -> Style {
        match level {
            1 => Style::default()
                .fg(self.accent)
                .add_modifier(Modifier::BOLD),
            2 => Style::default()
                .fg(self.success)
                .add_modifier(Modifier::BOLD),
            3 => Style::default()
                .fg(self.secondary)
                .add_modifier(Modifier::BOLD),
            _ => Style::default()
                .fg(self.warning)
                .add_modifier(Modifier::BOLD),
        }
    }
}
