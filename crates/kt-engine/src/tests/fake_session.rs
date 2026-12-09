//! Shared in-memory mock `DeviceSession` used by MTP transfer unit tests.

use crate::device::DeviceSession;
use anyhow::{Result, bail};
use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

#[derive(Default)]
pub(super) struct FakeState {
    pub(super) files: HashMap<String, (u64, Vec<u8>)>,
    pub(super) next_handle: u64,
    pub(super) puts: usize,
    pub(super) closed: usize,
    pub(super) corrupt_read: bool,
    pub(super) fail_close: bool,
}

pub(super) struct FakeSession {
    pub(super) state: Arc<Mutex<FakeState>>,
}

impl DeviceSession for FakeSession {
    fn ensure_kindle_thing_folder(&mut self) -> Result<u64> {
        Ok(42)
    }

    fn find_file(&mut self, _folder: u64, filename: &str) -> Result<Option<u64>> {
        Ok(self
            .state
            .lock()
            .unwrap()
            .files
            .get(filename)
            .map(|(h, _)| *h))
    }

    fn put_file(
        &mut self,
        _folder: u64,
        filename: &str,
        source: &Path,
        size: u64,
        on_progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<u64> {
        let mut st = self.state.lock().unwrap();
        if st.files.contains_key(filename) {
            bail!("overwrite attempted");
        }
        st.puts += 1;
        st.next_handle += 1;
        let h = st.next_handle;
        let data = fs::read(source)?;
        on_progress(size / 2, size.max(1));
        on_progress(size, size.max(1));
        st.files.insert(filename.to_owned(), (h, data));
        Ok(h)
    }

    fn get_file_size(&mut self, handle: u64) -> Result<u64> {
        let st = self.state.lock().unwrap();
        if st.corrupt_read {
            return Ok(7);
        }
        let (_, data) = st
            .files
            .values()
            .find(|(h, _)| *h == handle)
            .ok_or_else(|| anyhow::anyhow!("missing remote handle"))?;
        Ok(data.len() as u64)
    }

    fn close(&mut self) -> Result<()> {
        let mut st = self.state.lock().unwrap();
        st.closed += 1;
        if st.fail_close {
            bail!("unplugged");
        }
        Ok(())
    }
}
