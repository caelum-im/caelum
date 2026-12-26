// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Icons from the Lucide set, through gpui-icons.
//!
//! Text symbols such as "➤" depend on the platform's fonts, and Android's
//! text system has no fallback for them, so icons are SVG instead. Register
//! [`Assets`] with the application so GPUI can load them.

use crate::zoom::px;
use gpui::{Hsla, Styled as _, Svg};

pub use gpui_icons::LucideAssetSource as Assets;
pub use gpui_icons::LucideIcon as Icon;

/// `icon` at `size` logical pixels in `color`. GPUI paints an SVG only in
/// the color set on the element itself, not an inherited one.
pub fn icon(icon: Icon, size: f32, color: Hsla) -> Svg {
    icon.element().size(px(size)).flex_none().text_color(color)
}

#[cfg(test)]
mod tests {
    use gpui::AssetSource as _;

    use super::*;

    #[test]
    fn the_icons_in_use_load() {
        for icon in [
            Icon::ArrowDown,
            Icon::ArrowLeft,
            Icon::Ban,
            Icon::ChevronsDown,
            Icon::CircleArrowUp,
            Icon::CircleDot,
            Icon::Flag,
            Icon::Pin,
            Icon::PinOff,
            Icon::Settings,
            Icon::Star,
            Icon::StarOff,
            Icon::Tag,
            Icon::UserCog,
            Icon::Bell,
            Icon::BellOff,
            Icon::ChartBar,
            Icon::Check,
            Icon::CheckCheck,
            Icon::ChevronDown,
            Icon::ChevronRight,
            Icon::ChevronUp,
            Icon::ListOrdered,
            Icon::Circle,
            Icon::CircleCheck,
            Icon::Clock,
            Icon::Copy,
            Icon::CornerDownLeft,
            Icon::DoorOpen,
            Icon::Download,
            Icon::EllipsisVertical,
            Icon::Eye,
            Icon::EyeOff,
            Icon::FaceSlightlySmiling,
            Icon::FaceSlightlySmilingPlus,
            Icon::Sticker,
            Icon::File,
            Icon::Globe,
            Icon::Hash,
            Icon::Image,
            Icon::Inbox,
            Icon::Info,
            Icon::KeyRound,
            Icon::Layers,
            Icon::LayoutGrid,
            Icon::Link,
            Icon::Loader,
            Icon::Lock,
            Icon::MapPin,
            Icon::LockKeyhole,
            Icon::LockOpen,
            Icon::LogOut,
            Icon::MessageCircle,
            Icon::MessagesSquare,
            Icon::Maximize2,
            Icon::Mic,
            Icon::MicOff,
            Icon::Minimize2,
            Icon::Phone,
            Icon::PhoneOff,
            Icon::PhoneIncoming,
            Icon::PhoneMissed,
            Icon::PhoneOutgoing,
            Icon::MonitorSmartphone,
            Icon::Music,
            Icon::Paperclip,
            Icon::Pause,
            Icon::Pencil,
            Icon::Play,
            Icon::Plus,
            Icon::QrCode,
            Icon::Reply,
            Icon::Forward,
            Icon::ScreenShare,
            Icon::Search,
            Icon::SearchX,
            Icon::Send,
            Icon::Shield,
            Icon::ShieldAlert,
            Icon::ShieldCheck,
            Icon::ShieldX,
            Icon::SquarePen,
            Icon::Trash,
            Icon::Trash2,
            Icon::UserMinus,
            Icon::UserPlus,
            Icon::Users,
            Icon::SwitchCamera,
            Icon::Video,
            Icon::VideoOff,
            Icon::Volume2,
            Icon::VolumeX,
            Icon::X,
            Icon::ChevronLeft,
            Icon::ChevronsUp,
            Icon::CirclePlus,
            Icon::CornerUpRight,
            Icon::ExternalLink,
            Icon::Minus,
            Icon::SendHorizontal,
            Icon::Settings2,
            Icon::SlidersHorizontal,
            Icon::UserRound,
            Icon::ZoomIn,
            Icon::ZoomOut,
        ] {
            let svg = Assets.load(icon.asset_path()).unwrap().unwrap();
            assert!(svg.starts_with(b"<svg"), "{icon}");
        }
    }
}
