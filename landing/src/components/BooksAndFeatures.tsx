const BOOK_CAPABILITIES = [
  {
    title: 'Amazon Store parity',
    body: 'Full-color lockscreen covers, series grouping, and real page numbers instead of stripped personal docs.',
    icon: (
      <>
        <path d="M4 19.5A2.5 2.5 0 0 1 6.5 17H20" />
        <path d="M6.5 2H20v20H6.5A2.5 2.5 0 0 1 4 19.5v-15A2.5 2.5 0 0 1 6.5 2z" />
      </>
    ),
  },
  {
    title: 'Offline X‑Ray & Word Wise',
    body: 'Generates character indexes, key terms, and inline vocabulary hints locally without an Amazon account.',
    icon: (
      <>
        <circle cx="11" cy="11" r="7" />
        <path d="m20 20-3.5-3.5M11 8v6M8 11h6" />
      </>
    ),
  },
  {
    title: '6 reading styles & custom CSS',
    body: "Use the presets that come with the app or write custom CSS. Preview what it'll look like on your Kindle.",
    icon: (
      <>
        <path d="M4 7V4h16v3M9 20h6M12 4v16" />
      </>
    ),
  },
  {
    title: 'Print Replica or reflowable PDFs',
    body: 'Keep textbooks and papers pixel-exact as KFX Print Replica, or reflow prose PDFs to fit smaller screens.',
    icon: (
      <>
        <rect x="4" y="3" width="16" height="18" rx="2" />
        <path d="M8 8h8M8 12h8M8 16h5" />
      </>
    ),
  },
  {
    title: 'Auto-loaded TOC & chapters',
    body: 'Builds clean chapter navigation automatically from document headings, merged files, or saved web articles.',
    icon: (
      <>
        <path d="M8 6h12M8 12h12M8 18h12M4 6h.01M4 12h.01M4 18h.01" />
      </>
    ),
  },
  {
    title: '16 formats & web articles',
    body: 'Drop EPUB, PDF, DOCX, ODT, Markdown, HTML, LaTeX, Org, MOBI, AZW3, or paste any article URL.',
    icon: (
      <>
        <path d="M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71" />
        <path d="M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71" />
      </>
    ),
  },
] as const

export function BooksSection() {
  return (
    <section id="books" className="sec" aria-labelledby="books-heading">
      <div className="wrap">
        <div className="sec__head">
          <h2 id="books-heading">
            Sideloaded books that act like Kindle Store editions.
          </h2>
          <p>
            Every file is converted to the Kindle&apos;s native KFX format
            before it&apos;s copied, instead of relying on the AZW3 or MOBI
            formats.
          </p>
        </div>

        <ul className="book-matrix">
          {BOOK_CAPABILITIES.map((item) => (
            <li key={item.title} className="book-item">
              <span className="book-item__icon" aria-hidden="true">
                <svg
                  viewBox="0 0 24 24"
                  width="17"
                  height="17"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.7"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  aria-hidden="true"
                >
                  {item.icon}
                </svg>
              </span>
              <h3>{item.title}</h3>
              <p>{item.body}</p>
            </li>
          ))}
        </ul>
      </div>
    </section>
  )
}

export function FeaturesSection() {
  return (
    <section id="features" className="sec" aria-labelledby="features-heading">
      <div className="wrap">
        <div className="sec__head">
          <h2 id="features-heading">Everything else, in one app and CLI.</h2>
        </div>

        <div className="bento-grid">
          <article className="bento-card bento-card--wide">
            <div className="bento-card__top">
              <svg
                className="bento-card__icon"
                viewBox="0 0 24 24"
                width="18"
                height="18"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.75"
                strokeLinecap="round"
                strokeLinejoin="round"
                aria-hidden="true"
              >
                <circle cx="11" cy="11" r="7" />
                <path d="m20 20-3.5-3.5" />
              </svg>
              <h3>Built-in Z&#8209;Library &amp; comic search</h3>
              <p>
                Search books (signed in or guest) and online comic series from
                one modal. Chapters assemble into volumes automatically,
                including decimal specials like 125.5, over a parallel download
                queue.
              </p>
            </div>
          </article>

          <article className="bento-card bento-card--narrow">
            <div className="bento-card__top">
              <svg
                className="bento-card__icon"
                viewBox="0 0 24 24"
                width="18"
                height="18"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.75"
                strokeLinecap="round"
                strokeLinejoin="round"
                aria-hidden="true"
              >
                <rect x="5" y="2.5" width="14" height="19" rx="2" />
                <path d="M9 18h6" />
              </svg>
              <h3>On-device USB &amp; MTP manager</h3>
              <p>
                Fix covers, metadata, and <code>PDOC</code> tags directly on
                your Kindle, or pull books to reprocess without losing{' '}
                <code>.sdr</code> highlights.
              </p>
            </div>
          </article>

          <article className="bento-card bento-card--narrow">
            <div className="bento-card__top">
              <svg
                className="bento-card__icon"
                viewBox="0 0 24 24"
                width="18"
                height="18"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.75"
                strokeLinecap="round"
                strokeLinejoin="round"
                aria-hidden="true"
              >
                <path d="M12 3v18M3 12h18" />
                <rect x="4" y="4" width="16" height="16" rx="2.5" />
              </svg>
              <h3>Calibre, merging &amp; 2 GB auto-split</h3>
              <p>
                Browse Calibre libraries directly, merge chapters with an
                automatic TOC, and split multi-GB volumes at Kindle&apos;s
                2&nbsp;GB KFX ceiling.
              </p>
            </div>
          </article>

          <article className="bento-card bento-card--wide">
            <div className="bento-card__top">
              <svg
                className="bento-card__icon"
                viewBox="0 0 24 24"
                width="18"
                height="18"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.75"
                strokeLinecap="round"
                strokeLinejoin="round"
                aria-hidden="true"
              >
                <path d="M4 7V4h16v3M9 20h6M12 4v16" />
              </svg>
              <h3>Highlights, Vocabulary Builder &amp; fonts</h3>
              <p>
                Export deduplicated <code>My Clippings.txt</code> notes and{' '}
                <code>vocab.db</code> words to Markdown, JSON, Anki, or
                Readwise, and install custom <code>.ttf</code> and{' '}
                <code>.otf</code> reading fonts straight onto your Kindle.
              </p>
            </div>
          </article>

          <article className="bento-card bento-card--cli">
            <div className="bento-cli__copy">
              <svg
                className="bento-card__icon"
                viewBox="0 0 24 24"
                width="18"
                height="18"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.75"
                strokeLinecap="round"
                strokeLinejoin="round"
                aria-hidden="true"
              >
                <path d="m5 8 4 4-4 4M12 16h7" />
              </svg>
              <h3>
                Bundled <code>kt</code> CLI &amp; AI agent skill
              </h3>
              <p>
                Every desktop release ships the <code>kt</code> CLI with
                human-readable tables, strict <code>--json</code> envelopes, and
                live <code>--progress ndjson</code> streams.
              </p>
              <p>
                Install the <code>kindle-thing-cli</code> skill globally to{' '}
                <code>~/.agents/skills/</code> and{' '}
                <code>~/.claude/skills/</code> from Settings so coding agents
                can convert and manage books.
              </p>
            </div>

            <div className="bento-term">
              <div className="bento-term__head">
                <span className="mono">
                  $ kt book convert ./vol-04.cbz --send --json --progress ndjson
                </span>
              </div>
              <pre className="bento-term__out">
                <code>
                  {`{"event":"progress","op":"book.convert","current":227,"total":227,"rate":391.6,"rate_unit":"pages/s"}\n{"status":"ok","command":"book convert","data":{"output_mb":51.5,"sent_to":"Kindle Scribe 11\\""},"duration_ms":580}`}
                </code>
              </pre>
            </div>
          </article>
        </div>
      </div>
    </section>
  )
}
