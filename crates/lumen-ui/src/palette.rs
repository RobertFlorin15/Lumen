use std::path::PathBuf;

use lumen_core::{ExternalAppEntry, FolderEntry, SortOrder};

/// Active modal overlay rendered above the viewer canvas.
#[derive(Debug, Clone)]
pub enum ModalKind {
    CommandPalette {
        query: String,
        selected: usize,
    },
    QuickJump {
        query: String,
        selected: usize,
    },
    OpenWith {
        path: PathBuf,
        apps: Vec<ExternalAppEntry>,
        selected: usize,
        loading: bool,
    },
    ShortcutsHelp,
}

/// Executable actions surfaced inside the Command Palette (`Ctrl+Shift+P`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteCommand {
    OpenFile,
    SaveAs,
    SetAsWallpaper,
    OpenWith,
    ToggleGrid,
    ToggleFilmstrip,
    ToggleCompare,
    ToggleInspector,
    TogglePicker,
    ToggleCrop,
    ToggleAnnotate,
    SavePermanent,
    ExportFrame,
    FlagPick,
    FlagReject,
    FlagClear,
    TrashRejected,
    CopyPicked,
    ToggleSlideshow,
    Print,
    CycleSortOrder,
    SetSort(SortOrder),
    RotateCw,
    RotateCcw,
    FlipH,
    FlipV,
    CycleTheme,
    CycleCheckerboard,
    TogglePixelGrid,
    ToggleFullscreen,
    CopyImage,
    CopyFileUri,
    RevealInFileManager,
    MoveToTrash,
    UndoTrash,
    RunOcr,
    FindSimilar,
    ToggleSingleInstance,
    ShowShortcuts,
}

#[derive(Debug, Clone, Copy)]
pub struct PaletteCommandDef {
    pub id: PaletteCommand,
    pub label: &'static str,
    pub category: &'static str,
    pub shortcut: &'static str,
}

pub const PALETTE_COMMANDS: &[PaletteCommandDef] = &[
    PaletteCommandDef {
        id: PaletteCommand::OpenFile,
        label: "Open File…",
        category: "File",
        shortcut: "Ctrl+O",
    },
    PaletteCommandDef {
        id: PaletteCommand::SaveAs,
        label: "Save As…",
        category: "File",
        shortcut: "Ctrl+Shift+S",
    },
    PaletteCommandDef {
        id: PaletteCommand::Print,
        label: "Print Image…",
        category: "File",
        shortcut: "Ctrl+P",
    },
    PaletteCommandDef {
        id: PaletteCommand::OpenWith,
        label: "Open With…",
        category: "File",
        shortcut: "Shift+Enter",
    },
    PaletteCommandDef {
        id: PaletteCommand::SetAsWallpaper,
        label: "Set as Wallpaper",
        category: "Desktop",
        shortcut: "Ctrl+Shift+W",
    },
    PaletteCommandDef {
        id: PaletteCommand::RevealInFileManager,
        label: "Reveal in File Manager",
        category: "File",
        shortcut: "Ctrl+Shift+R",
    },
    PaletteCommandDef {
        id: PaletteCommand::ToggleGrid,
        label: "Toggle Grid Overview",
        category: "View",
        shortcut: "Ctrl+G",
    },
    PaletteCommandDef {
        id: PaletteCommand::ToggleFilmstrip,
        label: "Toggle Filmstrip",
        category: "View",
        shortcut: "B",
    },
    PaletteCommandDef {
        id: PaletteCommand::ToggleSlideshow,
        label: "Toggle Slideshow",
        category: "View",
        shortcut: "F5",
    },
    PaletteCommandDef {
        id: PaletteCommand::ToggleCompare,
        label: "Toggle Compare Mode",
        category: "Inspect",
        shortcut: "C",
    },
    PaletteCommandDef {
        id: PaletteCommand::ToggleInspector,
        label: "Toggle EXIF Inspector & Histogram",
        category: "Inspect",
        shortcut: "I",
    },
    PaletteCommandDef {
        id: PaletteCommand::TogglePicker,
        label: "Toggle Pixel Color Picker",
        category: "Inspect",
        shortcut: "P",
    },
    PaletteCommandDef {
        id: PaletteCommand::SavePermanent,
        label: "Save (Lossless Rotate / Copy)",
        category: "File",
        shortcut: "Ctrl+S",
    },
    PaletteCommandDef {
        id: PaletteCommand::ToggleAnnotate,
        label: "Toggle Screenshot Markup",
        category: "Edit",
        shortcut: "A",
    },
    PaletteCommandDef {
        id: PaletteCommand::ExportFrame,
        label: "Export Current Frame / Page as PNG",
        category: "File",
        shortcut: "",
    },
    PaletteCommandDef {
        id: PaletteCommand::FlagPick,
        label: "Flag as Picked",
        category: "Cull",
        shortcut: "M",
    },
    PaletteCommandDef {
        id: PaletteCommand::FlagReject,
        label: "Flag as Rejected",
        category: "Cull",
        shortcut: "X",
    },
    PaletteCommandDef {
        id: PaletteCommand::FlagClear,
        label: "Clear Flag",
        category: "Cull",
        shortcut: "U",
    },
    PaletteCommandDef {
        id: PaletteCommand::TrashRejected,
        label: "Move Rejected Photos to Trash",
        category: "Cull",
        shortcut: "",
    },
    PaletteCommandDef {
        id: PaletteCommand::CopyPicked,
        label: "Copy Picked Files to Clipboard",
        category: "Cull",
        shortcut: "",
    },
    PaletteCommandDef {
        id: PaletteCommand::ToggleCrop,
        label: "Toggle Quick Crop & Export",
        category: "Edit",
        shortcut: "Ctrl+E",
    },
    PaletteCommandDef {
        id: PaletteCommand::CycleSortOrder,
        label: "Cycle Sort Order",
        category: "Sort",
        shortcut: "Ctrl+Shift+O",
    },
    PaletteCommandDef {
        id: PaletteCommand::SetSort(SortOrder::NaturalNameAsc),
        label: "Sort: Name A→Z",
        category: "Sort",
        shortcut: "",
    },
    PaletteCommandDef {
        id: PaletteCommand::SetSort(SortOrder::NaturalNameDesc),
        label: "Sort: Name Z→A",
        category: "Sort",
        shortcut: "",
    },
    PaletteCommandDef {
        id: PaletteCommand::SetSort(SortOrder::ModifiedDesc),
        label: "Sort: Newest First",
        category: "Sort",
        shortcut: "",
    },
    PaletteCommandDef {
        id: PaletteCommand::SetSort(SortOrder::ModifiedAsc),
        label: "Sort: Oldest First",
        category: "Sort",
        shortcut: "",
    },
    PaletteCommandDef {
        id: PaletteCommand::SetSort(SortOrder::SizeDesc),
        label: "Sort: Largest First",
        category: "Sort",
        shortcut: "",
    },
    PaletteCommandDef {
        id: PaletteCommand::SetSort(SortOrder::SizeAsc),
        label: "Sort: Smallest First",
        category: "Sort",
        shortcut: "",
    },
    PaletteCommandDef {
        id: PaletteCommand::RotateCw,
        label: "Rotate 90° Clockwise",
        category: "Edit",
        shortcut: "R",
    },
    PaletteCommandDef {
        id: PaletteCommand::RotateCcw,
        label: "Rotate 90° Counter-Clockwise",
        category: "Edit",
        shortcut: "Shift+R",
    },
    PaletteCommandDef {
        id: PaletteCommand::FlipH,
        label: "Flip Horizontally",
        category: "Edit",
        shortcut: "H",
    },
    PaletteCommandDef {
        id: PaletteCommand::FlipV,
        label: "Flip Vertically",
        category: "Edit",
        shortcut: "V",
    },
    PaletteCommandDef {
        id: PaletteCommand::CycleTheme,
        label: "Cycle UI Theme",
        category: "Appearance",
        shortcut: "T",
    },
    PaletteCommandDef {
        id: PaletteCommand::CycleCheckerboard,
        label: "Cycle Transparency Background",
        category: "Appearance",
        shortcut: "",
    },
    PaletteCommandDef {
        id: PaletteCommand::TogglePixelGrid,
        label: "Toggle Pixel Grid (≥ 400%)",
        category: "View",
        shortcut: "G",
    },
    PaletteCommandDef {
        id: PaletteCommand::ToggleFullscreen,
        label: "Toggle Fullscreen",
        category: "View",
        shortcut: "F / F11",
    },
    PaletteCommandDef {
        id: PaletteCommand::CopyImage,
        label: "Copy Image to Clipboard",
        category: "Clipboard",
        shortcut: "Ctrl+C",
    },
    PaletteCommandDef {
        id: PaletteCommand::CopyFileUri,
        label: "Copy File URI to Clipboard",
        category: "Clipboard",
        shortcut: "Ctrl+Shift+C",
    },
    PaletteCommandDef {
        id: PaletteCommand::MoveToTrash,
        label: "Move to Trash",
        category: "File",
        shortcut: "Delete",
    },
    PaletteCommandDef {
        id: PaletteCommand::UndoTrash,
        label: "Undo Last Trash",
        category: "File",
        shortcut: "Ctrl+Z",
    },
    PaletteCommandDef {
        id: PaletteCommand::RunOcr,
        label: "Copy Text (Local OCR)",
        category: "Smart",
        shortcut: "Ctrl+T",
    },
    PaletteCommandDef {
        id: PaletteCommand::FindSimilar,
        label: "Find Similar Burst Shots",
        category: "Smart",
        shortcut: "Ctrl+Shift+D",
    },
    PaletteCommandDef {
        id: PaletteCommand::ToggleSingleInstance,
        label: "Toggle Single-Instance Reuse",
        category: "Desktop",
        shortcut: "",
    },
    PaletteCommandDef {
        id: PaletteCommand::ShowShortcuts,
        label: "Keyboard Shortcuts",
        category: "Help",
        shortcut: "? / F1",
    },
];

pub const SHORTCUT_GROUPS: &[(&str, &[(&str, &str)])] = &[
    (
        "Navigation & Files",
        &[
            ("Open File…", "Ctrl+O"),
            ("Save As…", "Ctrl+Shift+S"),
            ("Open With…", "Shift+Enter"),
            ("Grid Overview", "Ctrl+G"),
            ("Filmstrip", "B"),
            ("Quick Jump", "Ctrl+K"),
            ("Command Palette", "Ctrl+Shift+P"),
            ("Cycle Sort Order", "Ctrl+Shift+O"),
            ("Slideshow", "F5"),
            ("Previous / Next", "← / →"),
            ("First / Last", "Home / End"),
        ],
    ),
    (
        "View & Transform",
        &[
            ("Zoom In / Out", "Scroll / Pinch / + / -"),
            ("Fit / 100%", "0 / 1 / Double-click"),
            ("Rotate CW / CCW", "R / Shift+R"),
            ("Flip H / V", "H / V"),
            ("Pixel Grid (≥ 400%)", "G"),
            ("Cycle Theme", "T"),
            ("Fullscreen", "F / F11"),
        ],
    ),
    (
        "Inspect & Desktop",
        &[
            ("Compare Mode", "C (Tab / S)"),
            ("EXIF & Histogram", "I"),
            ("Color Picker", "P"),
            ("Quick Crop & Export", "Ctrl+E"),
            ("Screenshot Markup", "A"),
            ("Save (Lossless / Copy)", "Ctrl+S"),
            ("Pick / Reject / Unflag", "M / X / U"),
            ("Star Rating (0–5)", "Alt+0 … Alt+5"),
            ("Print Image", "Ctrl+P"),
            ("Set as Wallpaper", "Ctrl+Shift+W"),
            ("Copy Image / URI", "Ctrl+C / Ctrl+Shift+C"),
            ("Copy Text (OCR)", "Ctrl+T"),
            ("Find Similar Shots", "Ctrl+Shift+D"),
            ("Reveal in Files", "Ctrl+Shift+R"),
            ("Trash / Undo", "Delete / Ctrl+Z"),
        ],
    ),
];

/// Ranks a candidate string against space-separated lowercase query tokens (lower score = better).
fn match_score(haystack: &str, tokens: &[&str]) -> Option<usize> {
    let lower = haystack.to_ascii_lowercase();
    let mut score = 0usize;
    for tok in tokens {
        let pos = lower.find(tok)?;
        // Favor prefix and word-boundary matches slightly.
        let boundary_bonus = if pos == 0 {
            0
        } else if lower
            .as_bytes()
            .get(pos.saturating_sub(1))
            .is_some_and(|b| !b.is_ascii_alphanumeric())
        {
            2
        } else {
            10
        };
        score += pos + boundary_bonus;
    }
    Some(score)
}

/// Returns filtered command indices ordered by relevance.
pub fn filter_commands(query: &str) -> Vec<usize> {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    if tokens.is_empty() {
        return (0..PALETTE_COMMANDS.len()).collect();
    }
    let refs: Vec<&str> = tokens.iter().map(String::as_str).collect();
    let mut scored: Vec<(usize, usize)> = PALETTE_COMMANDS
        .iter()
        .enumerate()
        .filter_map(|(i, cmd)| {
            let hay = format!("{} {} {}", cmd.label, cmd.category, cmd.shortcut);
            match_score(&hay, &refs).map(|s| (s, i))
        })
        .collect();
    scored.sort_by_key(|&(score, idx)| (score, idx));
    scored.into_iter().map(|(_, idx)| idx).collect()
}

/// Returns filtered folder entry indices ordered by filename relevance.
pub fn filter_entries(entries: &[FolderEntry], query: &str) -> Vec<usize> {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    if tokens.is_empty() {
        return (0..entries.len()).collect();
    }
    let refs: Vec<&str> = tokens.iter().map(String::as_str).collect();
    let mut scored: Vec<(usize, usize)> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| match_score(&e.file_name, &refs).map(|s| (s, i)))
        .collect();
    scored.sort_by_key(|&(score, idx)| (score, idx));
    scored.into_iter().map(|(_, idx)| idx).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_commands_matches_multi_token_and_category() {
        let all = filter_commands("");
        assert_eq!(all.len(), PALETTE_COMMANDS.len());

        let wall = filter_commands("wallpaper");
        assert!(!wall.is_empty());
        assert_eq!(PALETTE_COMMANDS[wall[0]].id, PaletteCommand::SetAsWallpaper);

        let sort_new = filter_commands("sort newest");
        assert!(!sort_new.is_empty());
        assert_eq!(
            PALETTE_COMMANDS[sort_new[0]].id,
            PaletteCommand::SetSort(SortOrder::ModifiedDesc)
        );
    }

    #[test]
    fn filter_entries_prefers_prefix_and_handles_tokens() {
        let entries = vec![
            FolderEntry {
                path: PathBuf::from("/tmp/alpha_sunset.jpg"),
                file_name: "alpha_sunset.jpg".into(),
                modified: None,
                byte_len: 10,
            },
            FolderEntry {
                path: PathBuf::from("/tmp/sunset_01.png"),
                file_name: "sunset_01.png".into(),
                modified: None,
                byte_len: 20,
            },
            FolderEntry {
                path: PathBuf::from("/tmp/forest.webp"),
                file_name: "forest.webp".into(),
                modified: None,
                byte_len: 30,
            },
        ];
        let hits = filter_entries(&entries, "sunset");
        assert_eq!(hits, vec![1, 0]);
        assert_eq!(filter_entries(&entries, "sun 01"), vec![1]);
        assert!(filter_entries(&entries, "missing").is_empty());
    }
}
