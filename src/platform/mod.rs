mod clipboard;
mod file_urls;
mod ipc;
mod keybindings;
#[cfg(target_os = "macos")]
mod macos_picker;
mod picker;
mod shell;

#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub use clipboard::parse_clipboard_text_payload;
pub use clipboard::{
    ClipboardPayload, read_system_clipboard, read_system_clipboard_needs_background,
};
pub use file_urls::file_url_to_path;
#[allow(unused_imports)]
pub use ipc::{InstanceIpcGuard, notify_running_instance, start_instance_ipc};
pub use keybindings::{
    command_palette_keybinding, convert_keybinding, open_keybinding, paste_keybinding,
    quit_keybinding, search_keybinding, select_all_keybinding, settings_keybinding,
};
pub use kt_core::fs_util::{clean_path, release_unused_heap_memory, replace_file};
#[cfg(target_os = "macos")]
pub use macos_picker::{
    prompt_for_books_or_folders, prompt_for_filtered_files, prompt_for_filtered_folders,
};
#[cfg(target_os = "macos")]
pub use picker::folder_contains_supported_books;
#[cfg(any(target_os = "macos", test))]
pub use picker::{
    FolderFilterKind, SUPPORTED_COVER_SUFFIXES, SUPPORTED_FONT_SUFFIXES, validate_folder_selection,
};
pub use picker::{SUPPORTED_BOOK_SUFFIXES, path_matches_allowed_suffixes};
pub use shell::{open_folder, open_url, reveal_path};
