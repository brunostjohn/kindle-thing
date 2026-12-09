//! Adapter converting `kt_online::downloads::OnlineEvent` into `kt_engine::Event`.

use crate::{
    downloads::{OnlineEvent, OnlineEventSink},
    event::{Event, emit},
};
use async_channel::Sender;

pub(crate) fn online_event_sink(events: Sender<Event>) -> OnlineEventSink {
    OnlineEventSink::new(move |online_event| {
        let event = match online_event {
            OnlineEvent::ZlibSessionUpdated { session, notice } => {
                Event::ZlibSessionUpdated { session, notice }
            }
            OnlineEvent::ZlibAuthError { message } => Event::ZlibAuthError { message },
            OnlineEvent::ZlibDomainProbesReady { probes } => {
                Event::ZlibDomainProbesReady { probes }
            }
            OnlineEvent::OnlineSearchReady { results } => Event::OnlineSearchReady { results },
            OnlineEvent::ComicSeriesDetailsReady {
                request_id,
                details,
            } => Event::ComicSeriesDetailsReady {
                request_id,
                details,
            },
            OnlineEvent::ComicSeriesDetailsError {
                request_id,
                message,
            } => Event::ComicSeriesDetailsError {
                request_id,
                message,
            },
            OnlineEvent::BookSeriesDetailsReady { request_id, series } => {
                Event::BookSeriesDetailsReady { request_id, series }
            }
            OnlineEvent::BookSeriesDetailsError {
                request_id,
                message,
            } => Event::BookSeriesDetailsError {
                request_id,
                message,
            },
            OnlineEvent::DownloadQueueUpdated { snapshot } => {
                Event::DownloadQueueUpdated { snapshot }
            }
            OnlineEvent::OnlineDownloadCompleted { path, prefill } => {
                Event::OnlineDownloadCompleted { path, prefill }
            }
            OnlineEvent::OnlineNotice { message } => Event::OnlineNotice { message },
        };
        emit(&events, event);
    })
}
