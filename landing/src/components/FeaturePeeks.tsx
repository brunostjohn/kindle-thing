function BookDetailsPeek() {
  return (
    <div
      className="peek__frame"
      role="img"
      aria-label="Book details panel showing Dune by Frank Herbert with full-color cover art, series number 1, ISBN, and Book EBOK status"
    >
      <div className="peek__bar" aria-hidden="true">
        <span className="peek__bar-title">Book details</span>
        <span className="peek__status peek__status--ok">Book · EBOK</span>
      </div>

      <div className="peek__body peek__details" aria-hidden="true">
        <div className="peek__cover-col">
          <div className="peek__book-cover">
            <span className="peek__book-cover-top" />
            <span className="peek__book-cover-diamond" />
            <span className="peek__book-cover-bot" />
          </div>
          <div className="peek__cover-actions">
            <span className="shot__btn shot__btn--outline peek__mini-btn">
              <svg
                viewBox="0 0 24 24"
                width="11"
                height="11"
                aria-hidden="true"
              >
                <rect
                  width="18"
                  height="18"
                  x="3"
                  y="3"
                  rx="2"
                  ry="2"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="2"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
                <circle
                  cx="9"
                  cy="9"
                  r="2"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="2"
                />
                <path
                  d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="2"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
              </svg>
              Replace
            </span>
            <span className="shot__btn shot__btn--outline peek__mini-btn">
              Fetch
            </span>
          </div>
        </div>

        <div className="peek__fields">
          <div className="peek__field">
            <span className="peek__label">Title</span>
            <span className="peek__input">Dune</span>
          </div>
          <div className="peek__field">
            <span className="peek__label">Author</span>
            <span className="peek__input">Frank Herbert</span>
          </div>
          <div className="peek__field-row peek__field-row--series">
            <div className="peek__field">
              <span className="peek__label">Series</span>
              <span className="peek__input">Dune</span>
            </div>
            <div className="peek__field">
              <span className="peek__label">Vol #</span>
              <span className="peek__input peek__input--mono">1</span>
            </div>
          </div>
          <div className="peek__field-row">
            <div className="peek__field">
              <span className="peek__label">ISBN</span>
              <span className="peek__input peek__input--mono">
                9780441172719
              </span>
            </div>
            <div className="peek__field">
              <span className="peek__label">ASIN</span>
              <span className="peek__input peek__input--mono">B00B7NPRY8</span>
            </div>
          </div>
        </div>
      </div>
    </div>
  )
}

function CalibrePeek() {
  return (
    <div
      className="peek__frame"
      role="img"
      aria-label="Calibre library browser showing search and import controls for Dune, The Left Hand of Darkness, and Akira Vol. 1 with covers and series metadata"
    >
      <div className="peek__bar" aria-hidden="true">
        <span className="peek__bar-group">
          <svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true">
            <path
              d="M2.5 3.5h4a1.5 1.5 0 0 1 1.5 1.5v8a1.2 1.2 0 0 0-1.2-1.2H2.5V3.5Zm11 0h-4A1.5 1.5 0 0 0 8 5v8a1.2 1.2 0 0 1 1.2-1.2h4.3V3.5Z"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.25"
              strokeLinejoin="round"
            />
          </svg>
          <span className="peek__bar-title">Calibre Library</span>
        </span>
        <span className="peek__bar-meta">248 books</span>
      </div>

      <div className="peek__calibre-search" aria-hidden="true">
        <span className="peek__input peek__search-box">
          <svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true">
            <circle
              cx="7"
              cy="7"
              r="4.5"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.35"
            />
            <path
              d="m10.5 10.5 3 3"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.35"
              strokeLinecap="round"
            />
          </svg>
          <span>Search title, author, series, or tag…</span>
        </span>
        <span className="shot__btn shot__btn--primary peek__mini-btn">
          Import 2
        </span>
      </div>

      <div className="peek__calibre-list" aria-hidden="true">
        <div className="peek__calibre-row">
          <span className="peek__mini-cover peek__mini-cover--dune" />
          <div className="peek__calibre-info">
            <span className="peek__calibre-title">Dune</span>
            <span className="peek__calibre-sub">
              Frank Herbert · Dune #1 · EPUB · ★★★★★
            </span>
          </div>
          <span className="shot__btn shot__btn--outline peek__mini-btn peek__mini-btn--muted">
            In queue
          </span>
        </div>

        <div className="peek__calibre-row">
          <span className="peek__mini-cover peek__mini-cover--lh" />
          <div className="peek__calibre-info">
            <span className="peek__calibre-title">
              The Left Hand of Darkness
            </span>
            <span className="peek__calibre-sub">
              Ursula K. Le Guin · EPUB · ★★★★
            </span>
          </div>
          <span className="shot__btn shot__btn--outline peek__mini-btn">
            Add
          </span>
        </div>

        <div className="peek__calibre-row">
          <span className="peek__mini-cover peek__mini-cover--akira" />
          <div className="peek__calibre-info">
            <span className="peek__calibre-title">Akira Vol. 1</span>
            <span className="peek__calibre-sub">
              Katsuhiro Otomo · Akira #1 · CBZ
            </span>
          </div>
          <span className="shot__btn shot__btn--outline peek__mini-btn">
            Add
          </span>
        </div>
      </div>
    </div>
  )
}

function ComicPreviewPeek() {
  return (
    <div
      className="peek__frame"
      role="img"
      aria-label="Comic page preview showing right-to-left Guided View panels numbered 1 through 4 with panel boxes and image filters turned on"
    >
      <div className="peek__bar" aria-hidden="true">
        <span className="peek__bar-title">Page &amp; panel preview</span>
        <span className="peek__bar-meta peek__bar-meta--mono">12 / 364</span>
      </div>

      <div className="peek__body peek__comic" aria-hidden="true">
        <div className="peek__manga-page">
          <div className="peek__manga-top">
            <div className="peek__panel peek__panel--p2">
              <span className="peek__panel-num">2</span>
              <span className="peek__ink-bubble" />
              <span className="peek__ink-lines" />
            </div>
            <div className="peek__panel peek__panel--p1">
              <span className="peek__panel-num">1</span>
              <span className="peek__ink-skyline" />
            </div>
          </div>

          <div className="peek__panel peek__panel--p3">
            <span className="peek__panel-num">3</span>
            <span className="peek__ink-speed" />
          </div>

          <div className="peek__panel peek__panel--p4">
            <span className="peek__panel-num">4</span>
            <span className="peek__ink-horizon" />
          </div>
        </div>

        <div className="peek__comic-meta">
          <div className="peek__comic-group">
            <span className="peek__label">Reading direction</span>
            <div className="peek__seg">
              <span className="peek__seg-item is-active">Manga (RTL)</span>
              <span className="peek__seg-item">Comic</span>
            </div>
          </div>

          <div className="peek__comic-group">
            <span className="peek__label">Panel navigation</span>
            <div className="peek__seg">
              <span className="peek__seg-item is-active">Guided</span>
              <span className="peek__seg-item">Virtual</span>
            </div>
          </div>

          <div className="peek__comic-group">
            <span className="peek__label">Preview overlays</span>
            <div className="peek__switch-list">
              <div className="peek__switch-row">
                <span className="peek__switch-label">Panels</span>
                <span className="peek__switch is-on">
                  <span className="peek__switch-thumb" />
                </span>
              </div>
              <div className="peek__switch-row">
                <span className="peek__switch-label">Filters</span>
                <span className="peek__switch is-on">
                  <span className="peek__switch-thumb" />
                </span>
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>
  )
}

export function FeaturePeeks() {
  return (
    <section className="peeks" aria-label="Highlights">
      <div className="peek">
        <div className="peek__copy">
          <h2>Books that show up like Kindle Store editions.</h2>
          <p>
            Full-color covers on your library and lockscreen, proper series
            grouping, X-Ray, Word Wise, and popup footnotes. Kindle Thing looks
            up book metadata so sideloaded files appear as real Books. It also
            fetches missing covers from Open Library, and generates covers for
            coverless docs.
          </p>
        </div>
        <BookDetailsPeek />
      </div>

      <div className="peek peek--flip">
        <div className="peek__copy">
          <h2>Bring your Calibre library right over.</h2>
          <p>
            Already organize your books in Calibre? Point Kindle Thing at your
            library folder to search by title, author, series, or tags and add
            books to your queue with their covers and <code>metadata.opf</code>{' '}
            details already attached.
          </p>
        </div>
        <CalibrePeek />
      </div>

      <div className="peek">
        <div className="peek__copy">
          <h2>Manga and comics with Guided View.</h2>
          <p>
            Drop image folders or <code>.cbz</code>, <code>.cbr</code>,{' '}
            <code>.cb7</code>, and <code>.cbt</code> archives for automatic
            right-to-left manga, panel-by-panel Guided View, full-screen
            borders, crisp black ink, and dynamic two-page spreads. Preview
            pages and panel boxes before converting.
          </p>
        </div>
        <ComicPreviewPeek />
      </div>
    </section>
  )
}
