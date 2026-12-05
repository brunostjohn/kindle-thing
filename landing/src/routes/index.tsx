import { createFileRoute } from '@tanstack/react-router'
import { createServerFn } from '@tanstack/react-start'
import { getRequestHeaders } from '@tanstack/react-start/server'
import { useEffect, useRef, useState } from 'react'
import { BrandIcon } from '~/components/BrandIcon'
import { DownloadButton } from '~/components/DownloadButton'
import {
  DEFAULT_TARGET_ID,
  RELEASES_URL,
  REPO_URL,
  SPONSORS_URL,
  detectClientPlatform,
  detectPlatformFromHints,
  type PlatformId,
} from '~/lib/downloads'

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
    title: 'Comics & manga to KFX',
    description:
      'Drop image folders or .cbz archives to compile fixed-layout KFX (CONT v2) with covers, automatic RTL/LTR reading-direction detection, and nested subfolder chapter TOCs.',
  },
  {
    title: 'Smart image pipeline',
    description:
      'Tint-aware B&W auto-leveling, adaptive JPEG compression, outer margin cropping, vertical webtoon gutter slicing, Colorsoft/Kaleido 3 rainbow moiré suppression, and Keep, Split, or Rotate spreads.',
  },
  {
    title: 'Native EPUB & book support',
    description:
      'Pure-Rust EPUB 2 & 3 to reflowable KFX compiler (styles, covers, TOC, tables, vertical Japanese and RTL text) plus direct passthrough for DRM-free .mobi, .azw3, and .kfx files.',
  },
  {
    title: 'Direct USB MTP transfer',
    description:
      'Zero-polling Kindle USB hotplug auto-detection and byte-verified transfers over MTP (nusb on macOS and Linux, built-in WPD on Windows — no Zadig driver swap) with safe Eject.',
  },
  {
    title: 'Local and self-contained',
    description:
      'A standalone native Rust and GPUI desktop app. Everything runs locally in-process — no Calibre, no Kindle Previewer, no KindleGen, no Python, and no cloud uploads.',
  },
  {
    title: 'Offline queue & safe copies',
    description:
      'Convert books offline before plugging in your Kindle, leave source files read-only, never overwrite different files on device, and retry partial failures cleanly.',
  },
] as const

export const Route = createFileRoute('/')({
  loader: () => detectServerPlatform(),
  component: HomePage,
})

function HomePage() {
  const initialDetectedId = Route.useLoaderData()
  const [detectedId, setDetectedId] = useState<PlatformId | null>(
    initialDetectedId,
  )
  const [selectedId, setSelectedId] = useState<PlatformId>(
    initialDetectedId ?? DEFAULT_TARGET_ID,
  )
  const userOverrodeRef = useRef(false)

  useEffect(() => {
    let active = true
    void detectClientPlatform().then((resolved) => {
      if (!active) return
      setDetectedId(resolved)
      if (!userOverrodeRef.current && resolved) {
        setSelectedId(resolved)
      }
    })
    return () => {
      active = false
    }
  }, [])

  function handleSelect(id: PlatformId) {
    userOverrodeRef.current = true
    setSelectedId(id)
  }

  return (
    <div className="min-h-screen flex flex-col">
      <header className="w-full max-w-[660px] mx-auto px-5 sm:px-6 pt-7 pb-4 flex items-center justify-between gap-4">
        <div className="flex items-center gap-2.5">
          <BrandIcon className="size-6 shrink-0" />
          <span className="text-sm font-semibold tracking-tight">
            Kindle Thing
          </span>
        </div>

        <nav className="flex items-center gap-5 text-sm text-muted-foreground">
          <a
            href={RELEASES_URL}
            target="_blank"
            rel="noreferrer"
            className="transition-colors hover:text-foreground"
          >
            Releases
          </a>
          <a
            href={REPO_URL}
            target="_blank"
            rel="noreferrer"
            className="transition-colors hover:text-foreground"
          >
            GitHub
          </a>
        </nav>
      </header>

      <main className="flex-1 w-full max-w-[660px] mx-auto px-5 sm:px-6">
        <section className="pt-12 pb-14 sm:pt-16 sm:pb-16">
          <h1 className="text-3xl sm:text-[34px] font-semibold tracking-tight leading-[1.15] text-foreground">
            A quiet desktop app for getting comics, manga, and books onto your
            Kindle.
          </h1>

          <p className="mt-4 text-[15px] leading-relaxed text-muted-foreground max-w-[580px]">
            Kindle Thing is a fast, standalone native Rust app for macOS,
            Windows, and Linux. Drop in comic folders,{' '}
            <code className="font-mono text-[13px] text-foreground">.cbz</code>{' '}
            archives, or{' '}
            <code className="font-mono text-[13px] text-foreground">.epub</code>{' '}
            books to compile native KFX and transfer directly over USB — no
            Calibre, Kindle Previewer, Python, or cloud uploads.
          </p>

          <div className="mt-8">
            <DownloadButton
              selectedId={selectedId}
              detectedId={detectedId}
              onSelect={handleSelect}
              dropdownDirection="down"
            />
          </div>
        </section>

        <section className="border-t border-border py-12 sm:py-14">
          <h2 className="text-xs font-medium uppercase tracking-wider text-muted-foreground">
            Features
          </h2>

          <ul className="mt-5 divide-y divide-border">
            {FEATURES.map((feature) => (
              <li key={feature.title} className="py-4 first:pt-0 last:pb-0">
                <h3 className="text-[15px] font-medium text-foreground">
                  {feature.title}
                </h3>
                <p className="mt-1 text-sm leading-relaxed text-muted-foreground">
                  {feature.description}
                </p>
              </li>
            ))}
          </ul>
        </section>

        <section className="border-t border-border py-12 sm:py-14">
          <div className="rounded-[var(--radius)] border border-border bg-secondary p-6 sm:p-7">
            <h2 className="text-lg font-semibold tracking-tight text-foreground">
              Download Kindle Thing
            </h2>
            <p className="mt-1.5 text-sm text-muted-foreground">
              Free, open source, and standalone for macOS, Windows, and Linux on
              ARM64 and x64.
            </p>

            <div className="mt-5">
              <DownloadButton
                selectedId={selectedId}
                detectedId={detectedId}
                onSelect={handleSelect}
                dropdownDirection="up"
              />
            </div>
          </div>
        </section>
      </main>

      <footer className="w-full max-w-[660px] mx-auto px-5 sm:px-6 py-8 border-t border-border text-xs text-muted-foreground space-y-2">
        <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-1.5">
          <span>Kindle Thing · GPL-3.0</span>
          <div className="flex items-center gap-4">
            <a
              href={REPO_URL}
              target="_blank"
              rel="noreferrer"
              className="transition-colors hover:text-foreground"
            >
              GitHub
            </a>
            <a
              href={RELEASES_URL}
              target="_blank"
              rel="noreferrer"
              className="transition-colors hover:text-foreground"
            >
              Releases
            </a>
            <a
              href={SPONSORS_URL}
              target="_blank"
              rel="noreferrer"
              className="transition-colors hover:text-foreground"
            >
              Sponsors
            </a>
          </div>
        </div>
        <p className="text-[11px] leading-relaxed">
          Amazon, Kindle, Kindle Scribe, and Kindle Colorsoft are trademarks of
          Amazon.com, Inc. or its affiliates. This project is not affiliated
          with Amazon.
        </p>
      </footer>
    </div>
  )
}
