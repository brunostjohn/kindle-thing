pub use kt_ui_kit::appearance::apply_system;

use gpui_kit::App;
use kt_ui_kit::appearance::MenuActions;

pub fn setup_menus(cx: &mut App) {
    kt_ui_kit::appearance::setup_menus(
        cx,
        MenuActions {
            open_settings: Box::new(crate::OpenSettings),
            open_command_palette: Box::new(crate::OpenCommandPalette),
            quit: Box::new(crate::Quit),
            open_books: Box::new(crate::OpenBooks),
            paste_files: Box::new(crate::PasteFiles),
            convert_all: Box::new(crate::ConvertAll),
        },
    );
}
