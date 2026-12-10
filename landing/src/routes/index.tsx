import { createFileRoute } from '@tanstack/react-router'
import { createServerFn } from '@tanstack/react-start'
import { getRequestHeaders } from '@tanstack/react-start/server'
import appIcon from '~/assets/app-icon.png?w=88;176;264&enhanced'
import { AppScreenshot } from '~/components/AppScreenshot'
import { BenchmarkSection } from '~/components/BenchmarkSection'
import { BooksSection, FeaturesSection } from '~/components/BooksAndFeatures'
import { ComicShowcase } from '~/components/ComicShowcase'
import { DownloadButton } from '~/components/DownloadButton'
import { DownloadProvider } from '~/components/DownloadContext'
import { EnhancedImg } from '~/components/EnhancedImg'
import { SiteNav } from '~/components/SiteNav'
import { ClosingFooter, SpecsSection } from '~/components/SpecsAndFooter'
import { detectPlatformFromHints } from '~/lib/downloads'

const detectServerPlatform = createServerFn({ method: 'GET' }).handler(() => {
  const headers = getRequestHeaders()
  return detectPlatformFromHints({
    userAgent: headers.get('user-agent'),
    chPlatform: headers.get('sec-ch-ua-platform'),
    chArch: headers.get('sec-ch-ua-arch'),
  })
})

export const Route = createFileRoute('/')({
  loader: () => detectServerPlatform(),
  component: HomePage,
})

function HomePage() {
  const initialDetectedId = Route.useLoaderData()

  return (
    <DownloadProvider initialDetectedId={initialDetectedId}>
      <SiteNav />

      <main id="top">
        <section className="hero">
          <div className="wrap">
            <div className="hero__head">
              <EnhancedImg
                picture={appIcon}
                alt="Kindle Thing app icon"
                width={72}
                height={72}
                sizes="72px"
                fetchPriority="high"
                className="hero__icon"
              />

              <h1 className="hero__title">
                Drag &amp; drop books, comics, and manga onto your Kindle.
              </h1>

              <p className="hero__lead">
                Skip Calibre, KCC, and Kindle Previewer. Convert up to 400
                pages/sec on your GPU with AI upscaling for low-res scans and
                KFX files up to 50% smaller than KCC.
              </p>

              <div className="hero__cta">
                <DownloadButton dropdownDirection="down" />
              </div>
            </div>

            <div className="hero__shot">
              <AppScreenshot />
            </div>
          </div>
        </section>

        <BooksSection />
        <ComicShowcase />
        <BenchmarkSection />
        <FeaturesSection />
        <SpecsSection />
      </main>

      <ClosingFooter />
    </DownloadProvider>
  )
}
