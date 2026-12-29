//! Preferences symbols unified on bundled Lucide icons (2.25 stroke via `CrispIconAssets`).
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::Icon;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(super) enum SettingsIcon {
    General,
    Appearance,
    Terminal,
    Interaction,
    Highlighting,
    Network,
    RemoteDesktop,
    Monitoring,
    Vault,
    Cloud,
    History,
    Ai,
    Mcp,
    Plugins,
    Keyboard,
    Search,
    Check,
    Info,
    Close,
    Refresh,
    Delete,
    ExternalLink,
}

impl SettingsIcon {
    fn lucide(self) -> LucideIcon {
        match self {
            Self::General => LucideIcon::SlidersHorizontal,
            Self::Appearance => LucideIcon::Contrast,
            Self::Terminal => LucideIcon::SquareTerminal,
            Self::Interaction => LucideIcon::MousePointer2,
            Self::Highlighting => LucideIcon::Highlighter,
            Self::Network => LucideIcon::Network,
            Self::RemoteDesktop => LucideIcon::Monitor,
            Self::Monitoring => LucideIcon::Activity,
            Self::Vault => LucideIcon::ShieldCheck,
            Self::Cloud => LucideIcon::CloudUpload,
            Self::History => LucideIcon::Clock,
            Self::Ai => LucideIcon::Sparkles,
            Self::Mcp => LucideIcon::Plug,
            Self::Plugins => LucideIcon::Puzzle,
            Self::Keyboard => LucideIcon::Keyboard,
            Self::Search => LucideIcon::Search,
            Self::Check => LucideIcon::Check,
            Self::Info => LucideIcon::Info,
            Self::Close => LucideIcon::Close,
            Self::Refresh => LucideIcon::RefreshCw,
            Self::Delete => LucideIcon::Delete,
            Self::ExternalLink => LucideIcon::ExternalLink,
        }
    }

    pub(super) fn icon(self) -> Icon {
        Icon::new(self.lucide())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_window::SettingsSection;

    #[test]
    fn categories_keep_their_semantic_symbols() {
        assert_eq!(
            SettingsSection::ALL.map(SettingsSection::symbol),
            [
                SettingsIcon::General,
                SettingsIcon::Appearance,
                SettingsIcon::Terminal,
                SettingsIcon::Interaction,
                SettingsIcon::Highlighting,
                SettingsIcon::Network,
                SettingsIcon::RemoteDesktop,
                SettingsIcon::Monitoring,
                SettingsIcon::Vault,
                SettingsIcon::Cloud,
                SettingsIcon::History,
                SettingsIcon::Ai,
                SettingsIcon::Mcp,
                SettingsIcon::Plugins,
                SettingsIcon::Keyboard,
                SettingsIcon::Info,
            ],
        );
    }

    #[test]
    fn settings_icons_resolve_via_crisp_lucide_assets() {
        use crate::icon_assets::CrispIconAssets;
        use gpui_kit::AssetSource;

        for icon in [
            SettingsIcon::General,
            SettingsIcon::Appearance,
            SettingsIcon::Terminal,
            SettingsIcon::Interaction,
            SettingsIcon::Highlighting,
            SettingsIcon::Network,
            SettingsIcon::RemoteDesktop,
            SettingsIcon::Monitoring,
            SettingsIcon::Vault,
            SettingsIcon::Cloud,
            SettingsIcon::History,
            SettingsIcon::Ai,
            SettingsIcon::Mcp,
            SettingsIcon::Plugins,
            SettingsIcon::Keyboard,
            SettingsIcon::Search,
            SettingsIcon::Check,
            SettingsIcon::Info,
            SettingsIcon::Close,
            SettingsIcon::Refresh,
            SettingsIcon::Delete,
            SettingsIcon::ExternalLink,
        ] {
            let path = icon.lucide().path();
            let bytes = CrispIconAssets
                .load(path.as_ref())
                .unwrap()
                .unwrap_or_else(|| panic!("missing icon asset {path}"));
            let svg = std::str::from_utf8(bytes.as_ref()).unwrap();
            assert!(svg.contains("stroke-width=\"2.25\""), "{icon:?}: {path}");
        }
    }
}
