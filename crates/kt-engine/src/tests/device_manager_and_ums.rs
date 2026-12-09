//! Kindle device manager operations (list/delete/fonts/clippings) over MTP and USB Mass Storage.

use super::temp_dir;
use crate::{
    clippings,
    device::{self, DeviceSession, KindleDevice},
};
use anyhow::Result;
use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

#[test]
fn device_manager_lists_deletes_installs_fonts_and_extracts_clippings() {
    #[derive(Default)]
    struct MgrState {
        next_handle: u64,
        // folder_handle -> Vec<(handle, name, size, is_dir)>
        folders: HashMap<u64, Vec<(u64, String, u64, bool)>>,
        root_folders: HashMap<String, u64>,
        deleted: Vec<u64>,
        clippings_bytes: Option<Vec<u8>>,
    }
    struct MgrSession(Arc<Mutex<MgrState>>);
    impl DeviceSession for MgrSession {
        fn ensure_kindle_thing_folder(&mut self) -> Result<u64> {
            Ok(10)
        }
        fn ensure_root_folder(&mut self, name: &str) -> Result<Option<u64>> {
            let mut st = self.0.lock().unwrap();
            if let Some(&h) = st.root_folders.get(name) {
                return Ok(Some(h));
            }
            st.next_handle += 1;
            let h = st.next_handle;
            st.root_folders.insert(name.to_owned(), h);
            st.folders.entry(h).or_default();
            Ok(Some(h))
        }
        fn storage_info(&mut self) -> Result<Option<device::KindleStorageSummary>> {
            Ok(Some(device::KindleStorageSummary {
                free_bytes: 12_000_000_000,
                total_bytes: 16_000_000_000,
            }))
        }
        fn list_folder_entries(&mut self, folder: u64) -> Result<Vec<(u64, String, u64, bool)>> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .folders
                .get(&folder)
                .cloned()
                .unwrap_or_default())
        }
        fn delete_object(&mut self, handle: u64) -> Result<()> {
            let mut st = self.0.lock().unwrap();
            st.deleted.push(handle);
            for list in st.folders.values_mut() {
                list.retain(|(h, _, _, _)| *h != handle);
            }
            Ok(())
        }
        fn download_documents_file(&mut self, filename: &str) -> Result<Option<Vec<u8>>> {
            if filename == "My Clippings.txt" {
                Ok(self.0.lock().unwrap().clippings_bytes.clone())
            } else {
                Ok(None)
            }
        }
        fn find_file(&mut self, folder: u64, filename: &str) -> Result<Option<u64>> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .folders
                .get(&folder)
                .and_then(|entries| {
                    entries
                        .iter()
                        .find(|(_, n, _, _)| n == filename)
                        .map(|(h, _, _, _)| *h)
                }))
        }
        fn put_file(
            &mut self,
            folder: u64,
            filename: &str,
            _source: &Path,
            size: u64,
            _on_progress: &mut (dyn FnMut(u64, u64) + Send),
        ) -> Result<u64> {
            let mut st = self.0.lock().unwrap();
            st.next_handle += 1;
            let h = st.next_handle;
            st.folders
                .entry(folder)
                .or_default()
                .push((h, filename.to_owned(), size, false));
            Ok(h)
        }
        fn get_file_size(&mut self, _handle: u64) -> Result<u64> {
            Ok(0)
        }
        fn close(&mut self) -> Result<()> {
            Ok(())
        }
    }

    let root = temp_dir("dev-mgr");
    let state = Arc::new(Mutex::new(MgrState {
        next_handle: 100,
        folders: HashMap::from([
            (
                10,
                vec![
                    (20, "Dune-abc.kfx".into(), 2_500_000, false),
                    (21, "Dune-abc.sdr".into(), 0, true),
                    (22, "Akira-def.kfx".into(), 50_000_000, false),
                ],
            ),
            (21, vec![(30, "XRAY.entities.B001.asc".into(), 4096, false)]),
        ]),
        root_folders: HashMap::new(),
        deleted: Vec::new(),
        clippings_bytes: Some(
            b"Dune (Frank Herbert)\r\n- Your Highlight on page 12 | location 180-185 | Added on Friday, May 1, 2026 9:00:00 AM\r\n\r\nFear is the mind-killer.\r\n==========\r\n"
                .to_vec(),
        ),
    }));

    let mut dev = KindleDevice::with_session(Box::new(MgrSession(state.clone())), "Mock Kindle");

    // 1. Storage + List
    let storage = dev.refresh_storage().unwrap().unwrap();
    assert_eq!(storage.free_bytes, 12_000_000_000);
    let books = dev.list_books().unwrap();
    assert_eq!(books.len(), 2);

    // 2. Delete book + verify matching .sdr folder AND its child X-Ray file were deleted
    dev.delete_book("Dune-abc.kfx").unwrap();
    let books_after = dev.list_books().unwrap();
    assert_eq!(books_after.len(), 1);
    assert_eq!(books_after[0].filename, "Akira-def.kfx");
    let deleted = state.lock().unwrap().deleted.clone();
    assert!(deleted.contains(&20) && deleted.contains(&21) && deleted.contains(&30));

    // 3. Install fonts: valid TTF + valid OTF accepted, corrupt file rejected, duplicate skipped
    let ttf = root.join("Bookerly.ttf");
    let otf = root.join("Literata.otf");
    let bad = root.join("Fake.ttf");
    fs::write(&ttf, b"\x00\x01\x00\x00dummyttf").unwrap();
    fs::write(&otf, b"OTTOdummyotf").unwrap();
    fs::write(&bad, b"NOTAFONT").unwrap();
    let installed = dev.install_fonts(&[ttf.clone(), otf, bad]).unwrap();
    assert_eq!(installed, 2);
    let reinstalled = dev.install_fonts(&[ttf]).unwrap();
    assert_eq!(reinstalled, 0);

    // 4. Read My Clippings.txt & export Markdown + JSON
    let raw_clip = dev.read_clippings_text().unwrap().unwrap();
    let parsed = clippings::parse_clippings(&raw_clip);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].title, "Dune");
    let md = clippings::export_clippings_markdown(&parsed);
    assert!(md.contains("Fear is the mind-killer."));
    let json = clippings::export_clippings_json(&parsed).unwrap();
    assert!(json.contains("Frank Herbert"));

    let _ = fs::remove_dir_all(root);
}

#[test]
fn usb_mass_storage_kindle_session_copy_list_delete_fonts_and_clippings() {
    let root = temp_dir("ums-kindle");
    let vol = root.join("Kindle");
    fs::create_dir_all(vol.join("documents")).unwrap();
    fs::create_dir_all(vol.join("system/thumbnails")).unwrap();
    fs::write(
        vol.join("system/version.txt"),
        "Kindle 5.19.2 (467076 040)\n",
    )
    .unwrap();
    fs::write(
        vol.join("documents/My Clippings.txt"),
        "Dune (Frank Herbert)\r\n- Your Highlight on page 12 | location 180-185 | Added on Friday, May 1, 2026 9:00:00 AM\r\n\r\nThe spice must flow.\r\n==========\r\n",
    )
    .unwrap();

    assert!(device::is_kindle_volume_dir(&vol));
    assert!(!device::is_kindle_volume_dir(&root));

    let session = device::UsbMassStorageSession::open(vol.clone()).unwrap();
    let mut dev = KindleDevice::with_session(Box::new(session), "Kindle");

    // Prepare a converted book + sidecars to copy onto the volume
    let local_book_dir = root.join("local-book");
    fs::create_dir_all(local_book_dir.join("sidecars")).unwrap();
    let kfx_src = local_book_dir.join("book.kfx");
    let kfx_payload = b"CONTfake-kfx-payload-for-mass-storage-test";
    fs::write(&kfx_src, kfx_payload).unwrap();
    fs::write(
        local_book_dir.join("sidecars/thumbnail_B00TESTUMS_EBOK_portrait.jpg"),
        b"\xff\xd8\xff\xe0dummyjpg",
    )
    .unwrap();
    fs::write(
        local_book_dir.join("sidecars/XRAY.entities.B00TESTUMS.asc"),
        b"SQLite format 3\0",
    )
    .unwrap();

    let receipt = dev
        .copy(
            &kfx_src,
            "abcdef1234567890abcdef",
            kfx_payload.len() as u64,
            "Paperwhite Test",
            |_, _, _| {},
        )
        .unwrap();
    assert_eq!(receipt.bytes, kfx_payload.len() as u64);

    let copied_kfx = vol.join("documents/Kindle Thing/Paperwhite Test-abcdef1234567890.kfx");
    let copied_sdr = vol.join(
        "documents/Kindle Thing/Paperwhite Test-abcdef1234567890.sdr/XRAY.entities.B00TESTUMS.asc",
    );
    let copied_thumb = vol.join("system/thumbnails/thumbnail_B00TESTUMS_EBOK_portrait.jpg");
    assert!(copied_kfx.is_file());
    assert!(copied_sdr.is_file());
    assert!(copied_thumb.is_file());

    // List books
    let listed = dev.list_books().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].filename, "Paperwhite Test-abcdef1234567890.kfx");
    assert_eq!(listed[0].size, kfx_payload.len() as u64);

    // Install fonts
    let ttf = root.join("Literata.ttf");
    let invalid = root.join("Bad.ttf");
    fs::write(&ttf, b"\x00\x01\x00\x00dummyttf").unwrap();
    fs::write(&invalid, b"NOPE").unwrap();
    assert_eq!(dev.install_fonts(&[ttf, invalid]).unwrap(), 1);
    assert!(vol.join("fonts/Literata.ttf").is_file());

    // Read clippings
    let clip_text = dev.read_clippings_text().unwrap().unwrap();
    assert!(clip_text.contains("The spice must flow."));

    // Delete book removes both .kfx and .sdr folder
    dev.delete_book("Paperwhite Test-abcdef1234567890.kfx")
        .unwrap();
    assert!(!copied_kfx.exists());
    assert!(!copied_sdr.exists());
    assert!(dev.list_books().unwrap().is_empty());

    let _ = fs::remove_dir_all(root);
}
