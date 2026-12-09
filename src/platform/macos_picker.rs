use super::{
    FolderFilterKind, folder_contains_supported_books, path_matches_allowed_suffixes,
    validate_folder_selection,
};
use block2::RcBlock;
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{
    NSModalResponse, NSModalResponseOK, NSOpenPanel, NSOpenSavePanelDelegate, NSWorkspace,
};
use objc2_foundation::{
    NSCocoaErrorDomain, NSDictionary, NSError, NSLocalizedDescriptionKey, NSString, NSURL,
};
use std::{cell::Cell, path::PathBuf};

enum PickerFilter {
    Files(&'static [&'static str]),
    Folder(FolderFilterKind),
    FilesOrFolders(&'static [&'static str]),
}

struct FilterIvars {
    filter: PickerFilter,
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements and `FileFilterDelegate` does not
    // implement `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = FilterIvars]
    struct FileFilterDelegate;

    unsafe impl NSObjectProtocol for FileFilterDelegate {}

    unsafe impl NSOpenSavePanelDelegate for FileFilterDelegate {
        #[unsafe(method(panel:shouldEnableURL:))]
        unsafe fn panel_should_enable_url(&self, _sender: &AnyObject, url: &NSURL) -> bool {
            self.should_enable(url)
        }

        #[unsafe(method(panel:validateURL:error:))]
        unsafe fn panel_validate_url(
            &self,
            _sender: &AnyObject,
            url: &NSURL,
            out_error: Option<&mut *mut NSError>,
        ) -> bool {
            match self.validate_url(url) {
                Ok(()) => true,
                Err(err) => {
                    if let Some(out) = out_error {
                        *out = Retained::autorelease_ptr(err);
                    }
                    false
                }
            }
        }
    }
);

impl FileFilterDelegate {
    fn new(mtm: MainThreadMarker, filter: PickerFilter) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(FilterIvars { filter });
        // SAFETY: Standard `[NSObject init]` on freshly allocated subclass.
        unsafe { msg_send![super(this), init] }
    }

    fn is_browsable_directory(url: &NSURL, path: &std::path::Path) -> bool {
        if !path.is_dir() {
            return false;
        }
        // Allow browsing regular directories while greying out macOS packages (.app, .pages, etc.).
        let is_package = url
            .path()
            .is_some_and(|p| NSWorkspace::sharedWorkspace().isFilePackageAtPath(&p));
        !is_package
    }

    fn should_enable(&self, url: &NSURL) -> bool {
        if !url.isFileURL() {
            return false;
        }
        let Some(path) = url.to_file_path() else {
            return false;
        };
        match self.ivars().filter {
            PickerFilter::Files(suffixes) | PickerFilter::FilesOrFolders(suffixes) => {
                if path.is_dir() {
                    Self::is_browsable_directory(url, &path)
                } else {
                    path_matches_allowed_suffixes(&path, suffixes)
                }
            }
            PickerFilter::Folder(_) => Self::is_browsable_directory(url, &path),
        }
    }

    fn validate_url(&self, url: &NSURL) -> Result<(), Retained<NSError>> {
        match self.ivars().filter {
            PickerFilter::Files(_) => Ok(()),
            PickerFilter::Folder(kind) => {
                let Some(path) = url.to_file_path() else {
                    return Err(make_ns_error("Please choose a local folder."));
                };
                validate_folder_selection(&path, kind).map_err(make_ns_error)
            }
            PickerFilter::FilesOrFolders(suffixes) => {
                let Some(path) = url.to_file_path() else {
                    return Err(make_ns_error("Please choose a local file or folder."));
                };
                if path.is_dir() {
                    if validate_folder_selection(&path, FolderFilterKind::ComicFolder).is_ok()
                        || validate_folder_selection(&path, FolderFilterKind::CalibreLibrary)
                            .is_ok()
                        || folder_contains_supported_books(&path, suffixes)
                    {
                        Ok(())
                    } else {
                        Err(make_ns_error(
                            "Choose a supported book file, comic image folder, Calibre library, or folder of books.",
                        ))
                    }
                } else if path_matches_allowed_suffixes(&path, suffixes) {
                    Ok(())
                } else {
                    Err(make_ns_error("That file type isn't supported."))
                }
            }
        }
    }
}

fn make_ns_error(message: &str) -> Retained<NSError> {
    let desc = NSString::from_str(message);
    let desc_obj: &AnyObject = desc.as_ref();
    // SAFETY: `NSLocalizedDescriptionKey` and `NSCocoaErrorDomain` are static Foundation constants.
    unsafe {
        let user_info = NSDictionary::from_slices(&[NSLocalizedDescriptionKey], &[desc_obj]);
        NSError::errorWithDomain_code_userInfo(NSCocoaErrorDomain, 256, Some(&user_info))
    }
}

#[derive(Clone, Copy)]
enum ResultGuard {
    Files(&'static [&'static str]),
    Folders,
    FilesOrFolders(&'static [&'static str]),
}

fn run_open_panel(
    prompt: &str,
    multiple: bool,
    choose_files: bool,
    choose_directories: bool,
    filter: PickerFilter,
) -> async_channel::Receiver<Option<Vec<PathBuf>>> {
    let (tx, rx) = async_channel::bounded(1);
    let Some(mtm) = MainThreadMarker::new() else {
        let _ = tx.send_blocking(None);
        return rx;
    };

    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(choose_files);
    panel.setCanChooseDirectories(choose_directories);
    panel.setAllowsMultipleSelection(multiple);
    panel.setCanCreateDirectories(false);
    panel.setResolvesAliases(false);
    if !prompt.is_empty() {
        panel.setPrompt(Some(&NSString::from_str(prompt)));
    }

    let guard = match filter {
        PickerFilter::Files(s) => ResultGuard::Files(s),
        PickerFilter::Folder(_) => ResultGuard::Folders,
        PickerFilter::FilesOrFolders(s) => ResultGuard::FilesOrFolders(s),
    };
    let delegate = FileFilterDelegate::new(mtm, filter);
    // SAFETY: `delegate` is retained inside `handler` until the panel finishes and clears it.
    unsafe {
        panel.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    }

    let done_tx = Cell::new(Some(tx));
    let panel_ref = panel.clone();
    let handler = RcBlock::new(move |response: NSModalResponse| {
        // Keep delegate alive through the full panel session, then detach cleanly.
        let _keep_delegate = &delegate;
        // SAFETY: Clearing the weak delegate reference on the main thread when dismissed.
        unsafe {
            panel_ref.setDelegate(None);
        }
        let Some(tx) = done_tx.take() else {
            return;
        };
        let selected = (response == NSModalResponseOK).then(|| {
            panel_ref
                .URLs()
                .iter()
                .filter(|u| u.isFileURL())
                .filter_map(|u| u.to_file_path())
                .filter(|p| match guard {
                    ResultGuard::Files(s) => path_matches_allowed_suffixes(p, s),
                    ResultGuard::Folders => p.is_dir(),
                    ResultGuard::FilesOrFolders(s) => {
                        p.is_dir() || path_matches_allowed_suffixes(p, s)
                    }
                })
                .collect::<Vec<_>>()
        });
        let _ = tx.send_blocking(selected);
    });

    panel.beginWithCompletionHandler(&handler);
    rx
}

pub fn prompt_for_filtered_files(
    prompt: &str,
    multiple: bool,
    allowed_suffixes: &'static [&'static str],
) -> async_channel::Receiver<Option<Vec<PathBuf>>> {
    run_open_panel(
        prompt,
        multiple,
        true,
        false,
        PickerFilter::Files(allowed_suffixes),
    )
}

pub fn prompt_for_filtered_folders(
    prompt: &str,
    multiple: bool,
    kind: FolderFilterKind,
) -> async_channel::Receiver<Option<Vec<PathBuf>>> {
    run_open_panel(prompt, multiple, false, true, PickerFilter::Folder(kind))
}

pub fn prompt_for_books_or_folders(
    prompt: &str,
    multiple: bool,
    allowed_suffixes: &'static [&'static str],
) -> async_channel::Receiver<Option<Vec<PathBuf>>> {
    run_open_panel(
        prompt,
        multiple,
        true,
        true,
        PickerFilter::FilesOrFolders(allowed_suffixes),
    )
}
