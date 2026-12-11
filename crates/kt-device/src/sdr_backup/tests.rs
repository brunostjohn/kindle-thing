use super::*;
use crate::device::UsbMassStorageSession;
use std::sync::{Arc, Mutex};

fn make_mock_kindle_vol(label: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("kt-sdr-backup-{label}-{}", uuid::Uuid::new_v4()));
    let vol = root.join("Kindle");
    fs::create_dir_all(vol.join("documents/Kindle Thing")).unwrap();
    fs::create_dir_all(vol.join("system")).unwrap();
    fs::write(
        vol.join("system/version.txt"),
        "Kindle Paperwhite 12 5.19.2\n",
    )
    .unwrap();
    vol
}

#[test]
fn backup_list_and_restore_nested_and_flat_sdr_folders() {
    let vol = make_mock_kindle_vol("roundtrip");
    let root = vol.parent().unwrap().to_path_buf();
    let backups_root = root.join("backups");

    let flat_sdr = vol.join("documents/Kindle Thing/Akira-1111222233334444.sdr");
    let nested_sdr =
        vol.join("documents/Kindle Thing/Frank Herbert/Dune/Dune-abcdef0123456789.sdr");
    fs::create_dir_all(&flat_sdr).unwrap();
    fs::create_dir_all(nested_sdr.join("assets")).unwrap();

    fs::write(flat_sdr.join("Akira.mbp1"), b"akira-progress-v1").unwrap();
    fs::write(nested_sdr.join("Dune.kfx-yjr"), b"dune-reading-state-v1").unwrap();
    fs::write(nested_sdr.join("assets/bookmarks.dat"), b"bookmark-12").unwrap();

    let session = UsbMassStorageSession::open(vol.clone()).unwrap();
    let mut dev = KindleDevice::with_session(Box::new(session), "Kindle Paperwhite");

    let mut progress_steps = Vec::new();
    let summary = backup_device_sdrs(&mut dev, &backups_root, |msg, p| {
        progress_steps.push((msg.to_owned(), p));
    })
    .unwrap();

    assert_eq!(summary.device_name, "Kindle Paperwhite");
    assert_eq!(summary.book_count, 2);
    assert_eq!(summary.file_count, 3);
    assert_eq!(
        summary.total_bytes,
        (b"akira-progress-v1".len() + b"dune-reading-state-v1".len() + b"bookmark-12".len()) as u64
    );
    assert!(summary.path.join("manifest.json").is_file());
    assert!(
        summary
            .path
            .join("files/Frank Herbert/Dune/Dune-abcdef0123456789.sdr/assets/bookmarks.dat")
            .is_file()
    );
    assert!((progress_steps.last().unwrap().1 - 1.0).abs() < 1e-5);

    // Create a second backup slightly later and verify newest-first ordering
    std::thread::sleep(std::time::Duration::from_millis(5));
    let summary2 = backup_device_sdrs(&mut dev, &backups_root, |_, _| {}).unwrap();
    let listed = list_sdr_backups(&backups_root);
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].id, summary2.id);
    assert_eq!(listed[1].id, summary.id);

    // Wipe and overwrite reading state on the Kindle, then restore from first backup
    fs::remove_dir_all(&nested_sdr).unwrap();
    fs::write(flat_sdr.join("Akira.mbp1"), b"overwritten-stale-state").unwrap();

    let (restored_folders, restored_files) =
        restore_device_sdrs(&mut dev, &summary.path, |_, _| {}).unwrap();
    assert_eq!(restored_folders, 2);
    assert_eq!(restored_files, 3);
    assert_eq!(
        fs::read(flat_sdr.join("Akira.mbp1")).unwrap(),
        b"akira-progress-v1"
    );
    assert_eq!(
        fs::read(nested_sdr.join("Dune.kfx-yjr")).unwrap(),
        b"dune-reading-state-v1"
    );
    assert_eq!(
        fs::read(nested_sdr.join("assets/bookmarks.dat")).unwrap(),
        b"bookmark-12"
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn backup_skips_oversized_files_and_restore_deletes_existing_before_mtp_reupload() {
    #[derive(Default)]
    struct StrictMtpState {
        next_handle: u64,
        // folder_handle -> Vec<(handle, name, is_dir, reported_size)>
        folders: HashMap<u64, Vec<(u64, String, bool, u64)>>,
        blobs: HashMap<u64, Vec<u8>>,
        deleted: Vec<u64>,
    }
    struct StrictMtpSession(Arc<Mutex<StrictMtpState>>);

    impl DeviceSession for StrictMtpSession {
        fn ensure_kindle_thing_folder(&mut self) -> Result<u64> {
            Ok(1)
        }
        fn ensure_subfolder(&mut self, parent: u64, name: &str) -> Result<Option<u64>> {
            let mut st = self.0.lock().unwrap();
            if let Some((h, _, _, _)) = st
                .folders
                .get(&parent)
                .and_then(|list| list.iter().find(|(_, n, d, _)| *d && n == name))
            {
                return Ok(Some(*h));
            }
            st.next_handle += 1;
            let h = st.next_handle;
            st.folders
                .entry(parent)
                .or_default()
                .push((h, name.to_owned(), true, 0));
            st.folders.entry(h).or_default();
            Ok(Some(h))
        }
        fn list_folder_entries(&mut self, folder: u64) -> Result<Vec<(u64, String, u64, bool)>> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .folders
                .get(&folder)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|(h, n, d, sz)| (h, n, sz, d))
                .collect())
        }
        fn download_object(&mut self, handle: u64) -> Result<Vec<u8>> {
            self.0
                .lock()
                .unwrap()
                .blobs
                .get(&handle)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("missing blob {handle}"))
        }
        fn find_file(&mut self, folder: u64, filename: &str) -> Result<Option<u64>> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .folders
                .get(&folder)
                .and_then(|list| list.iter().find(|(_, n, d, _)| !*d && n == filename))
                .map(|(h, _, _, _)| *h))
        }
        fn delete_object(&mut self, handle: u64) -> Result<()> {
            let mut st = self.0.lock().unwrap();
            st.deleted.push(handle);
            st.blobs.remove(&handle);
            for list in st.folders.values_mut() {
                list.retain(|(h, _, _, _)| *h != handle);
            }
            Ok(())
        }
        fn put_file(
            &mut self,
            _folder: u64,
            _filename: &str,
            _source: &Path,
            _size: u64,
            _on_progress: &mut (dyn FnMut(u64, u64) + Send),
        ) -> Result<u64> {
            bail!("unused")
        }
        fn put_bytes(&mut self, folder: u64, filename: &str, bytes: &[u8]) -> Result<u64> {
            let mut st = self.0.lock().unwrap();
            // Simulate strict MTP: refuse duplicate filename if caller didn't delete first.
            if st
                .folders
                .get(&folder)
                .is_some_and(|list| list.iter().any(|(_, n, d, _)| !*d && n == filename))
            {
                bail!("duplicate object on MTP: {filename}");
            }
            st.next_handle += 1;
            let h = st.next_handle;
            st.folders.entry(folder).or_default().push((
                h,
                filename.to_owned(),
                false,
                bytes.len() as u64,
            ));
            st.blobs.insert(h, bytes.to_vec());
            Ok(h)
        }
        fn get_file_size(&mut self, handle: u64) -> Result<u64> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .blobs
                .get(&handle)
                .map_or(0, |b| b.len() as u64))
        }
        fn close(&mut self) -> Result<()> {
            Ok(())
        }
    }

    let state = Arc::new(Mutex::new(StrictMtpState {
        next_handle: 50,
        folders: HashMap::from([
            (1, vec![(10, "Book-0123456789abcdef.sdr".into(), true, 0)]),
            (
                10,
                vec![
                    (11, "Book.mbp1".into(), false, 10),
                    (12, "huge.bin".into(), false, MAX_SDR_FILE_BYTES + 1),
                ],
            ),
        ]),
        blobs: HashMap::from([(11, b"state-orig".to_vec())]),
        deleted: Vec::new(),
    }));

    let root = std::env::temp_dir().join(format!("kt-sdr-mtp-{}", uuid::Uuid::new_v4()));
    let mut dev = KindleDevice::with_session(
        Box::new(StrictMtpSession(Arc::clone(&state))),
        "Kindle Scribe",
    );

    let summary = backup_device_sdrs(&mut dev, &root, |_, _| {}).unwrap();
    assert_eq!(summary.book_count, 1);
    assert_eq!(summary.file_count, 1);
    assert_eq!(summary.total_bytes, 10);

    // Restoring onto the same MTP device must delete handle 11 first before re-uploading
    let (folders, files) = restore_device_sdrs(&mut dev, &summary.path, |_, _| {}).unwrap();
    assert_eq!(folders, 1);
    assert_eq!(files, 1);
    assert!(state.lock().unwrap().deleted.contains(&11));

    let _ = fs::remove_dir_all(root);
}
