import { createFileRoute } from '@tanstack/react-router'
import { createServerFn } from '@tanstack/react-start'
import { getRequestHeaders } from '@tanstack/react-start/server'
import appIcon from '~/assets/app-icon.png?w=88;176;264&enhanced'
import { AppScreenshot } from '~/components/AppScreenshot'
import { DownloadButton } from '~/components/DownloadButton'
import { DownloadProvider } from '~/components/DownloadContext'
import { EnhancedImg } from '~/components/EnhancedImg'
import { FeaturePeeks } from '~/components/FeaturePeeks'
import { detectPlatformFromHints, REPO_URL } from '~/lib/downloads'

const detectServerPlatform = createServerFn({ method: 'GET' }).handler(() => {
  const headers = getRequestHeaders()
  return detectPlatformFromHints({
    userAgent: headers.get('user-agent'),
    chPlatform: headers.get('sec-ch-ua-platform'),
    chArch: headers.get('sec-ch-ua-arch'),
  })
})

const FEATURES = [
  {
    title: 'Every document format, plus web articles.',
    description:
      'Drop DRM-free EPUB, PDF (Print Replica or reflowable text), DOCX, ODT, Markdown, HTML, RTF, TXT, FB2, LaTeX, Org, AsciiDoc, MOBI, or AZW3 files, or paste a web article URL straight into your queue.',
  },
  {
    title: 'Manage your Kindle over USB.',
    description:
      'Works with modern MTP Kindles and older USB Mass Storage models. Check free storage, remove finished books along with their .sdr folders, and eject safely from the app.',
  },
  {
    title: 'Custom reading fonts and highlight exports.',
    description:
      'Install .ttf and .otf fonts straight into your Kindle fonts folder, and export deduplicated My Clippings.txt highlights and notes to Markdown and JSON.',
  },
  {
    title: 'Fixes rainbow stripes on Kindle Colorsoft.',
    description:
      'Clears diagonal halftone moiré on color e-ink screens, turns washed-out grey scans into black ink on white paper while keeping color pages intact, and slices or scrolls tall webtoons cleanly.',
  },
  {
    title: 'Reading typography presets and custom CSS.',
    description:
      'Pick from six reading styles (Publisher, Novel, Modern, Compact, Accessible, Technical), tune line height, indents, spacing, and chapter drop caps, or inject custom CSS with a live e-ink preview.',
  },
  {
    title: 'Merge chapters and volumes in one click.',
    description:
      'Queue separate manga chapters or individual documents and merge them into one multi-chapter volume or anthology with a clickable Kindle table of contents.',
  },
] as const

const SPECS = [
  {
    label: 'Books & docs',
    value:
      'EPUB · PDF · DOCX · ODT · MD · HTML · RTF · TXT · FB2 · TEX · ORG · ADOC · MOBI · AZW3 · KFX · Web URL',
    mono: true,
  },
  {
    label: 'Comics & manga',
    value: 'Image folders · CBZ · CBR · CB7 · CBT',
    mono: true,
  },
  {
    label: 'Kindle devices',
    value: 'MTP (Scribe, Colorsoft, Paperwhite) and USB Mass Storage Kindles',
    mono: false,
  },
  {
    label: 'Platforms',
    value:
      'macOS (Apple Silicon & Intel) · Windows (x64 & ARM64) · Linux (x86_64 & ARM64)',
    mono: false,
  },
] as const

export const Route = createFileRoute('/')({
  loader: () => detectServerPlatform(),
  component: HomePage,
})

function HomePage() {
  const initialDetectedId = Route.useLoaderData()

  return (
    <DownloadProvider initialDetectedId={initialDetectedId}>
      <div className="page">
        <main className="wrap">
          <section className="hero">
            <EnhancedImg
              picture={appIcon}
              alt="Kindle Thing app icon"
              width={88}
              height={88}
              sizes="88px"
              fetchPriority="high"
              className="hero__icon"
            />

            <h1>Kindle Thing</h1>

            <p className="hero__lead">
              Convert e-books, PDFs, documents, web articles, comics, and manga
              to Kindle KFX and manage your Kindle over USB without juggling
              Calibre, KCC, and Kindle Previewer.
            </p>

            <div className="hero__cta">
              <DownloadButton dropdownDirection="down" />
            </div>
          </section>

          <section className="preview" aria-label="App preview">
            <AppScreenshot />
          </section>

          <FeaturePeeks />

          <section className="features" aria-label="More features">
            <ul className="feature-grid">
              {FEATURES.map((feature) => (
                <li key={feature.title} className="feature-item">
                  <h2>{feature.title}</h2>
                  <p>{feature.description}</p>
                </li>
              ))}
            </ul>
          </section>

          <section className="specs" aria-label="Supported formats and devices">
            <dl className="spec-list">
              {SPECS.map((spec) => (
                <div key={spec.label} className="spec-row">
                  <dt>{spec.label}</dt>
                  <dd className={spec.mono ? 'spec-row__mono' : undefined}>
                    {spec.value}
                  </dd>
                </div>
              ))}
            </dl>
          </section>

          <section className="bottom-cta" aria-label="Download">
            <DownloadButton dropdownDirection="up" />

            <p className="bottom-links">
              <a href={REPO_URL} target="_blank" rel="noreferrer">
                GitHub
              </a>
              <span>·</span>
              <a
                href="https://x.com/brunostjohn"
                target="_blank"
                rel="noreferrer"
              >
                Twitter
              </a>
              <span>·</span>
              <span>GPL-3.0 open source</span>
            </p>
          </section>
        </main>
      </div>
    </DownloadProvider>
  )
}
