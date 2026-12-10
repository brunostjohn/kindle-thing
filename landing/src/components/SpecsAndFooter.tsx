import { DownloadButton } from '~/components/DownloadButton'
import { RELEASES_URL, REPO_URL } from '~/lib/downloads'

const SPECS = [
  {
    label: 'Books & docs',
    value:
      'EPUB · PDF (Print Replica or reflowable) · DOCX · ODT · MD · HTML · RTF · TXT · FB2 · TEX · ORG · ADOC · MOBI · AZW3 · KFX · Web URL',
    mono: true,
  },
  {
    label: 'Comics & manga',
    value: 'CBZ · CBR · CB7 · CBT · Image folders · Vertical webtoons',
    mono: true,
  },
  {
    label: 'Kindle models',
    value:
      'Scribe 11" (2025) · Scribe Colorsoft · Colorsoft · Paperwhite 12 & 11 · Basic 11 · Oasis · Voyage (MTP & USB Mass Storage)',
    mono: false,
  },
  {
    label: 'Platforms & GPU',
    value:
      'macOS DMG (Metal) · Windows MSI (DirectX 12 / DirectML) · Linux AppImage (Vulkan) · Auto-updates app, kt CLI, ONNX models & agent skill',
    mono: false,
  },
] as const

export function SpecsSection() {
  return (
    <section id="specs" className="sec sec--specs" aria-label="Compatibility">
      <div className="wrap">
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
      </div>
    </section>
  )
}

export function ClosingFooter() {
  return (
    <footer className="footer">
      <div className="wrap footer__inner">
        <DownloadButton dropdownDirection="up" />

        <p className="footer__links">
          <a href={REPO_URL} target="_blank" rel="noreferrer">
            GitHub
          </a>
          <span aria-hidden="true">·</span>
          <a href={RELEASES_URL} target="_blank" rel="noreferrer">
            Releases
          </a>
          <span aria-hidden="true">·</span>
          <a href="https://x.com/brunostjohn" target="_blank" rel="noreferrer">
            Twitter
          </a>
          <span aria-hidden="true">·</span>
          <span>GPL-3.0 open source</span>
        </p>
      </div>
    </footer>
  )
}
