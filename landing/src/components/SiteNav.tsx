import { useEffect, useState } from 'react'
import appIcon from '~/assets/app-icon.png?w=64;128&enhanced'
import { useDownload } from '~/components/DownloadContext'
import { EnhancedImg } from '~/components/EnhancedImg'
import { getDownloadTarget, REPO_URL } from '~/lib/downloads'

const NAV_LINKS = [
  { href: '#books', label: 'Books' },
  { href: '#comics', label: 'Comics' },
  { href: '#benchmarks', label: 'Benchmarks' },
  { href: '#features', label: 'Features' },
] as const

export function SiteNav() {
  const { selectedId } = useDownload()
  const target = getDownloadTarget(selectedId)
  const [menuOpen, setMenuOpen] = useState(false)

  useEffect(() => {
    if (!menuOpen) return
    function onKey(event: KeyboardEvent) {
      if (event.key === 'Escape') setMenuOpen(false)
    }
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [menuOpen])

  return (
    <header className="nav">
      <div className="wrap nav__inner">
        <a className="skip-link" href="#top">
          Skip to content
        </a>

        <a className="nav__brand" href="#top">
          <EnhancedImg
            picture={appIcon}
            alt=""
            width={24}
            height={24}
            sizes="24px"
            className="nav__icon"
          />
          <span>Kindle Thing</span>
        </a>

        <nav className="nav__links" aria-label="Primary">
          {NAV_LINKS.map((item) => (
            <a key={item.href} href={item.href} className="nav__link">
              {item.label}
            </a>
          ))}
        </nav>

        <div className="nav__actions">
          <a
            href={REPO_URL}
            target="_blank"
            rel="noreferrer"
            className="nav__link nav__gh"
          >
            GitHub
          </a>
          <a className="nav__dl" href={target.url} rel="noopener">
            Download
          </a>
          <button
            type="button"
            className="nav__burger"
            aria-label={menuOpen ? 'Close menu' : 'Open menu'}
            aria-expanded={menuOpen}
            aria-controls="mobile-nav"
            onClick={() => setMenuOpen((prev) => !prev)}
          >
            <svg viewBox="0 0 20 20" width="18" height="18" aria-hidden="true">
              {menuOpen ? (
                <path
                  d="M5 5l10 10M15 5L5 15"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.6"
                  strokeLinecap="round"
                />
              ) : (
                <path
                  d="M3 6h14M3 10h14M3 14h14"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.6"
                  strokeLinecap="round"
                />
              )}
            </svg>
          </button>
        </div>
      </div>

      {menuOpen && (
        <div id="mobile-nav" className="nav-sheet">
          <nav className="nav-sheet__links" aria-label="Mobile">
            {NAV_LINKS.map((item) => (
              <a
                key={item.href}
                href={item.href}
                className="nav-sheet__link"
                onClick={() => setMenuOpen(false)}
              >
                {item.label}
              </a>
            ))}
            <a
              href={REPO_URL}
              target="_blank"
              rel="noreferrer"
              className="nav-sheet__link"
              onClick={() => setMenuOpen(false)}
            >
              GitHub
            </a>
          </nav>
          <a
            className="nav__dl nav-sheet__cta"
            href={target.url}
            rel="noopener"
            onClick={() => setMenuOpen(false)}
          >
            Download for {target.osLabel} ({target.archLabel})
          </a>
        </div>
      )}
    </header>
  )
}
