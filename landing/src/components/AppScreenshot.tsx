function CoverArt({ variant }: { variant: 'akira' | 'dune' | 'ddia' }) {
  if (variant === 'ddia') {
    return (
      <span className="shot__cover shot__cover--ddia">
        <span className="shot__cover-rule" />
        <span className="shot__cover-lines">
          <i />
          <i />
          <i />
        </span>
        <span className="shot__cover-tag">PDF</span>
      </span>
    )
  }

  return (
    <span className={`shot__cover shot__cover--${variant}`}>
      <span className="shot__cover-top" />
      <span className="shot__cover-diamond" />
      <span className="shot__cover-bot" />
    </span>
  )
}

export function AppScreenshot() {
  return (
    <div
      className="shot"
      role="img"
      aria-label="Kindle Thing desktop app showing Akira Vol. 1, Dune, and Designing Data-Intensive Applications queued to convert and copy to a connected Kindle Paperwhite with 18.4 GB free"
    >
      <div className="shot__titlebar" aria-hidden="true">
        <span className="shot__lights">
          <i className="shot__light--red" />
          <i className="shot__light--yellow" />
          <i className="shot__light--green" />
        </span>
        <span className="shot__title">Kindle Thing</span>
      </div>

      <div className="shot__topbar" aria-hidden="true">
        <div className="shot__tabs">
          <span className="shot__tab is-active">
            Queue <span className="shot__count">3</span>
          </span>
          <span className="shot__tab">
            Completed <span className="shot__count">1</span>
          </span>
        </div>

        <div className="shot__device">
          <span className="shot__pill">
            <span className="shot__dot" />
            <span className="shot__devname">Kindle Paperwhite</span>
            <span className="shot__devsub">· 18.4 GB free</span>
          </span>

          <span className="shot__btn shot__btn--outline shot__btn--sm shot__eject">
            Eject
          </span>

          <span className="shot__icon-btn">
            <svg viewBox="0 0 16 16" width="15" height="15" aria-hidden="true">
              <path
                d="M2 4.5A1.5 1.5 0 0 1 3.5 3h2.8l1.2 1.5h5A1.5 1.5 0 0 1 14 6v1H2V4.5Zm0 2.5h12l-1 5.2a1.3 1.3 0 0 1-1.3 1.05H4.3A1.3 1.3 0 0 1 3 12.2L2 7Z"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.25"
                strokeLinejoin="round"
              />
            </svg>
          </span>

          <span className="shot__icon-btn">
            <svg viewBox="0 0 24 24" width="15" height="15" aria-hidden="true">
              <path
                d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.9"
                strokeLinecap="round"
                strokeLinejoin="round"
              />
              <circle
                cx="12"
                cy="12"
                r="3"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.9"
              />
            </svg>
          </span>
        </div>
      </div>

      <div className="shot__content" aria-hidden="true">
        <div className="shot__drop">
          <span className="shot__drop-left">
            <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
              <path
                d="M8 10V3m0 0L5.2 5.8M8 3l2.8 2.8M2.5 10.5v1.8A1.2 1.2 0 0 0 3.7 13.5h8.6a1.2 1.2 0 0 0 1.2-1.2v-1.8"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.3"
                strokeLinecap="round"
                strokeLinejoin="round"
              />
            </svg>
            <span className="shot__drop-text">
              Drop books, PDFs, comics, or folders.
            </span>
          </span>

          <div className="shot__drop-btns">
            <span className="shot__btn shot__btn--outline shot__btn--sm">
              <svg
                viewBox="0 0 16 16"
                width="13"
                height="13"
                aria-hidden="true"
              >
                <circle
                  cx="8"
                  cy="8"
                  r="5.5"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.25"
                />
                <path
                  d="M2.6 8h10.8M8 2.5c1.6 1.5 2.4 3.4 2.4 5.5S9.6 12 8 13.5C6.4 12 5.6 10.1 5.6 8S6.4 4 8 2.5Z"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.15"
                />
              </svg>
              Web URL
            </span>
            <span className="shot__btn shot__btn--outline shot__btn--sm">
              <svg
                viewBox="0 0 16 16"
                width="13"
                height="13"
                aria-hidden="true"
              >
                <path
                  d="M2.5 3.5h4a1.5 1.5 0 0 1 1.5 1.5v8a1.2 1.2 0 0 0-1.2-1.2H2.5V3.5Zm11 0h-4A1.5 1.5 0 0 0 8 5v8a1.2 1.2 0 0 1 1.2-1.2h4.3V3.5Z"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.25"
                  strokeLinejoin="round"
                />
              </svg>
              Calibre
            </span>
            <span className="shot__btn shot__btn--outline shot__btn--sm">
              <svg
                viewBox="0 0 16 16"
                width="13"
                height="13"
                aria-hidden="true"
              >
                <path
                  d="M2.2 4.5A1.3 1.3 0 0 1 3.5 3.2h2.7l1.1 1.3h5.2a1.3 1.3 0 0 1 1.3 1.3v5.7a1.3 1.3 0 0 1-1.3 1.3h-9a1.3 1.3 0 0 1-1.3-1.3v-7ZM8 7v3.4M6.3 8.7h3.4"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.25"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
              </svg>
              Comic folder
            </span>
            <span className="shot__btn shot__btn--outline shot__btn--sm">
              <svg
                viewBox="0 0 16 16"
                width="13"
                height="13"
                aria-hidden="true"
              >
                <path
                  d="M4 2.5h5l3 3v8a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1v-10a1 1 0 0 1 1-1Zm5 0v3h3M8 7.5v3.4M6.3 9.2h3.4"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.25"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
              </svg>
              Book files
            </span>
          </div>
        </div>

        <div className="shot__list">
          <div className="shot__row">
            <CoverArt variant="akira" />
            <div className="shot__row-body">
              <div className="shot__row-title">Akira Vol. 1</div>
              <div className="shot__row-sub">Manga · 364 pages · 184.0 MB</div>
              <div className="shot__row-status">Queued</div>
            </div>
          </div>

          <div className="shot__row">
            <CoverArt variant="dune" />
            <div className="shot__row-body">
              <div className="shot__row-title">Dune</div>
              <div className="shot__row-sub">Book · 4.2 MB</div>
              <div className="shot__row-status">Ready to copy</div>
            </div>
          </div>

          <div className="shot__row">
            <CoverArt variant="ddia" />
            <div className="shot__row-body">
              <div className="shot__row-title">
                Designing Data-Intensive Applications
              </div>
              <div className="shot__row-sub">PDF · 24.8 MB</div>
              <div className="shot__row-status">Queued</div>
            </div>
          </div>
        </div>
      </div>

      <div className="shot__footer" aria-hidden="true">
        <span className="shot__btn shot__btn--outline">Convert only</span>
        <span className="shot__btn shot__btn--primary">
          <svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true">
            <path
              d="M3 8h10m0 0L9.5 4.5M13 8l-3.5 3.5"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.5"
              strokeLinecap="round"
              strokeLinejoin="round"
            />
          </svg>
          Convert &amp; copy
        </span>
      </div>
    </div>
  )
}
