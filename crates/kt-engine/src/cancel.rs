//! Shared per-job cancellation flag registry and RAII cleanup guard.

use crate::images;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

pub(crate) type CancelMap = Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>;

pub(crate) struct CancelFlagGuard {
    map: CancelMap,
    id: String,
    flag: Arc<AtomicBool>,
}

impl Drop for CancelFlagGuard {
    fn drop(&mut self) {
        let mut map = self
            .map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if map
            .get(&self.id)
            .is_some_and(|cur| Arc::ptr_eq(cur, &self.flag))
        {
            map.remove(&self.id);
        }
    }
}

pub(crate) fn acquire_cancel_flag(
    cancel_flags: &CancelMap,
    id: &str,
) -> Option<(Arc<AtomicBool>, CancelFlagGuard)> {
    let mut map = cancel_flags
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if map
        .get(id)
        .is_some_and(|existing| existing.load(Ordering::Relaxed))
    {
        map.remove(id);
        return None;
    }
    let flag = map
        .entry(id.to_owned())
        .or_insert_with(|| Arc::new(AtomicBool::new(false)))
        .clone();
    Some((
        Arc::clone(&flag),
        CancelFlagGuard {
            map: Arc::clone(cancel_flags),
            id: id.to_owned(),
            flag,
        },
    ))
}

pub(crate) fn is_cancelled_error(error: &anyhow::Error, cancel_flag: &AtomicBool) -> bool {
    if cancel_flag.load(Ordering::Relaxed) {
        return true;
    }
    let msg = error.to_string();
    msg.contains(images::CANCELLED_ERROR_MARKER) || msg.contains("Transfer cancelled.")
}
