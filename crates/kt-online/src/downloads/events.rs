//! Decoupled event model and sink emitted by [`super::OnlineManager`].

use super::types::{DownloadQueueSnapshot, DownloadedBookPrefill, UnifiedSearchResults};
use crate::{
    comics_online::ComicSeriesDetails,
    zlibrary::{BookSeriesGroup, ZlibDomainProbe, ZlibSession},
};
use std::{path::PathBuf, sync::Arc};

/// Events produced asynchronously by [`super::OnlineManager`].
#[derive(Clone, Debug)]
pub enum OnlineEvent {
    ZlibSessionUpdated {
        session: ZlibSession,
        notice: Option<String>,
    },
    ZlibAuthError {
        message: String,
    },
    ZlibDomainProbesReady {
        probes: Vec<ZlibDomainProbe>,
    },
    OnlineSearchReady {
        results: UnifiedSearchResults,
    },
    ComicSeriesDetailsReady {
        request_id: u64,
        details: ComicSeriesDetails,
    },
    ComicSeriesDetailsError {
        request_id: u64,
        message: String,
    },
    BookSeriesDetailsReady {
        request_id: u64,
        series: BookSeriesGroup,
    },
    BookSeriesDetailsError {
        request_id: u64,
        message: String,
    },
    DownloadQueueUpdated {
        snapshot: DownloadQueueSnapshot,
    },
    OnlineDownloadCompleted {
        path: PathBuf,
        prefill: Option<DownloadedBookPrefill>,
    },
    OnlineNotice {
        message: String,
    },
}

/// Cloneable thread-safe event sink for [`super::OnlineManager`].
#[derive(Clone)]
pub struct OnlineEventSink {
    handler: Arc<dyn Fn(OnlineEvent) + Send + Sync>,
}

impl OnlineEventSink {
    pub fn new<F>(handler: F) -> Self
    where
        F: Fn(OnlineEvent) + Send + Sync + 'static,
    {
        Self {
            handler: Arc::new(handler),
        }
    }

    pub fn from_sender(sender: async_channel::Sender<OnlineEvent>) -> Self {
        Self::new(move |ev| {
            let _ = sender.send_blocking(ev);
        })
    }

    pub fn emit(&self, event: OnlineEvent) {
        (self.handler)(event);
    }
}
