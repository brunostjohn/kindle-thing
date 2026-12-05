import { createFileRoute } from '@tanstack/react-router'
import { createServerFn } from '@tanstack/react-start'
import { getRequestHeaders } from '@tanstack/react-start/server'
import appIcon from '~/assets/app-icon.png?w=88;176;264&enhanced'
import { AppScreenshot } from '~/components/AppScreenshot'
import { DownloadButton } from '~/components/DownloadButton'
import { DownloadProvider } from '~/components/DownloadContext'
import { EnhancedImg } from '~/components/EnhancedImg'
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
    title: 'Native Kindle support.',
    description:
      'Plug in your Kindle over USB and it shows up right in the app. Convert books offline whenever you want, then copy them straight across.',
  },
  {
    title: 'E-books with full-color covers.',
    description:
      'Drop in DRM-free .epub, .mobi, .azw3, or .kfx files. Books show up on your Kindle with their covers in color and original formatting.',
  },
  {
    title: 'Manga reads the right way automatically.',
    description:
      'Drop in image folders or .cbz files. Kindle Thing detects right-to-left manga versus western comics on its own and turns subfolders into chapters.',
  },
  {
    title: 'Fixes rainbow stripes on Kindle Colorsoft.',
    description:
      'Manga shading often turns into distracting rainbow stripes on color Kindle screens. Kindle Thing clears them out before the pages ever reach your device.',
  },
  {
    title: 'True blacks and smaller comic files.',
    description:
      'Washed-out grey scans come out as black ink on white paper, while color pages stay untouched. Oversized volumes shrink down so more books fit on your Kindle.',
  },
  {
    title: 'Full-screen panels and clean webtoons.',
    description:
      'Artwork fills your Kindle screen without wasted white borders. Tall vertical webtoons slice into readable pages, and two-page spreads can stay whole, split, or rotate.',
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
              Drag and drop e-books, comics, and manga straight onto your Kindle
              without juggling Calibre, KCC, and Kindle Previewer.
            </p>

            <div className="hero__cta">
              <DownloadButton dropdownDirection="down" />
            </div>
          </section>

          <section className="preview" aria-label="App preview">
            <AppScreenshot />
          </section>

          <section className="features" aria-label="Features">
            <ul className="feature-grid">
              {FEATURES.map((feature) => (
                <li key={feature.title} className="feature-item">
                  <h2>{feature.title}</h2>
                  <p>{feature.description}</p>
                </li>
              ))}
            </ul>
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
