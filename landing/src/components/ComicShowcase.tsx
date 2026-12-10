import { useState } from 'react'
import bwLightAfter from '~/assets/compare/bw-light-after.png?w=520;780&enhanced'
import bwLightKcc from '~/assets/compare/bw-light-kcc.png?w=520;780&enhanced'
import bwTextAfter from '~/assets/compare/bw-text-after.png?w=520;780&enhanced'
import bwTextKcc from '~/assets/compare/bw-text-kcc.png?w=520;780&enhanced'
import colorP47After from '~/assets/compare/color-p47-after.jpg?w=520;880&enhanced'
import colorP47Before from '~/assets/compare/color-p47-before.jpg?w=520;880&enhanced'
import colorP59After from '~/assets/compare/color-p59-after.jpg?w=480;760&enhanced'
import dn4CoverAfter from '~/assets/compare/dn4-cover-after.jpg?w=480;640&enhanced'
import dn4CoverKcc from '~/assets/compare/dn4-cover-kcc.jpg?w=480;640&enhanced'
import edgepopAfter from '~/assets/compare/edgepop-after.jpg?w=420;560&enhanced'
import edgepopBefore from '~/assets/compare/edgepop-before.jpg?w=420;560&enhanced'
import rainbowAfter from '~/assets/compare/rainbow-after.png?w=420;520&enhanced'
import rainbowBefore from '~/assets/compare/rainbow-before.png?w=420;520&enhanced'
import upscaleAfter from '~/assets/compare/upscale-after.jpg?w=420;560&enhanced'
import upscaleBefore from '~/assets/compare/upscale-before.jpg?w=420;560&enhanced'
import { EnhancedImg } from '~/components/EnhancedImg'
import { ImageWipe } from '~/components/ImageWipe'

type GeometryMode = 'stitch' | 'deskew' | 'webtoon'

const GUIDED_SPOTLIGHTS = [
  { id: 1, left: '53.86%', top: '0%', width: '43.86%', height: '29.29%' },
  { id: 2, left: '73.41%', top: '30.74%', width: '26.59%', height: '32.61%' },
  { id: 3, left: '73.52%', top: '64.94%', width: '26.48%', height: '27.56%' },
  { id: 4, left: '53.86%', top: '31.02%', width: '19.2%', height: '62.19%' },
  { id: 5, left: '24.32%', top: '0%', width: '23.41%', height: '28.86%' },
  { id: 6, left: '0%', top: '0%', width: '23.98%', height: '29%' },
  { id: 7, left: '20.11%', top: '30.59%', width: '27.73%', height: '20.2%' },
  { id: 8, left: '3.18%', top: '30.74%', width: '16.7%', height: '20.2%' },
  { id: 9, left: '0%', top: '52.38%', width: '48.07%', height: '47.62%' },
] as const

function GuidedViewMockup() {
  const [active, setActive] = useState<number>(1)

  return (
    <div className="trick-visual trick-visual--guided">
      <div className="gv-frame">
        <EnhancedImg
          picture={colorP59After}
          alt="Death Note spread demonstrating Guided View right-to-left panel spotlighting across all 9 panels"
          sizes="(max-width: 768px) 92vw, 360px"
          loading="lazy"
          className="gv-frame__img"
        />
        <div className="gv-frame__overlay">
          {GUIDED_SPOTLIGHTS.map((panel) => {
            const isActive = active === panel.id
            return (
              <button
                key={panel.id}
                type="button"
                className={`gv-panel${isActive ? ' is-active' : ''}`}
                style={{
                  left: panel.left,
                  top: panel.top,
                  width: panel.width,
                  height: panel.height,
                }}
                aria-label={`Spotlight Guided View panel ${panel.id} of 9`}
                aria-pressed={isActive}
                onPointerEnter={(event) => {
                  if (event.pointerType === 'mouse') setActive(panel.id)
                }}
                onClick={() => setActive(panel.id)}
              >
                <span className="gv-panel__badge">{panel.id}</span>
              </button>
            )
          })}
        </div>
      </div>
    </div>
  )
}

function GeometryMockup() {
  const [mode, setMode] = useState<GeometryMode>('stitch')

  return (
    <div className="trick-visual trick-visual--geom">
      <div className="geom-canvas" aria-hidden="true">
        {mode === 'stitch' && (
          <div className="geom-stitch">
            <div className="geom-page geom-page--left">
              <span className="geom-blk geom-blk--top" />
              <span className="geom-blk geom-blk--bot" />
            </div>
            <span className="geom-seam" />
            <div className="geom-page geom-page--right">
              <span className="geom-blk geom-blk--top" />
              <span className="geom-blk geom-blk--bot" />
            </div>
            <span className="geom-badge">98.4% seam match</span>
          </div>
        )}

        {mode === 'deskew' && (
          <div className="geom-deskew">
            <div className="geom-deskew__ghost" />
            <div className="geom-deskew__level">
              <span className="geom-blk geom-blk--top" />
              <span className="geom-deskew__split">
                <span className="geom-blk" />
                <span className="geom-blk" />
              </span>
            </div>
            <span className="geom-horizon" />
            <span className="geom-badge">−2.8° → 0.0°</span>
          </div>
        )}

        {mode === 'webtoon' && (
          <div className="geom-webtoon">
            <div className="geom-strip">
              <span className="geom-strip__panel" />
              <span className="geom-strip__cut" />
              <span className="geom-strip__panel geom-strip__panel--mid" />
              <span className="geom-strip__cut" />
              <span className="geom-strip__panel" />
            </div>
            <span className="geom-badge">Blank-gutter slice</span>
          </div>
        )}
      </div>

      <fieldset className="geom-tabs" aria-label="Page geometry preview">
        {(
          [
            ['stitch', 'Stitch'],
            ['deskew', 'Deskew'],
            ['webtoon', 'Webtoon'],
          ] as const
        ).map(([key, label]) => (
          <button
            key={key}
            type="button"
            className={`geom-tabs__btn${mode === key ? ' is-active' : ''}`}
            aria-pressed={mode === key}
            onClick={() => setMode(key)}
          >
            {label}
          </button>
        ))}
      </fieldset>
    </div>
  )
}

function FormatRaceMockup() {
  return (
    <div
      className="trick-visual trick-visual--race"
      role="img"
      aria-label="Per-page compression race selecting 4-bit E-Ink PNG at 178 KB over MozJPEG at 241 KB alongside zoom tiles for large spreads"
    >
      <div className="race-head" aria-hidden="true">
        <span className="mono">Page 42 · B&amp;W + text</span>
        <span className="race-hdv">
          <svg
            viewBox="0 0 16 16"
            width="12"
            height="12"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.3"
            aria-hidden="true"
          >
            <rect x="1.5" y="1.5" width="13" height="13" rx="1.5" />
            <path d="M5.8 1.5v13M10.2 1.5v13M1.5 5.8h13M1.5 10.2h13" />
          </svg>
          Zoom tiles
        </span>
      </div>

      <div className="race-list" aria-hidden="true">
        <div className="race-row race-row--win">
          <div className="race-row__top">
            <span className="race-row__name">4-bit E&#8209;Ink PNG</span>
            <span className="race-row__val mono">178 KB · Winner</span>
          </div>
          <div className="race-track">
            <span
              className="race-fill race-fill--win"
              style={{ width: '74%' }}
            />
          </div>
        </div>

        <div className="race-row">
          <div className="race-row__top">
            <span className="race-row__name">MozJPEG Q82</span>
            <span className="race-row__val mono">241 KB</span>
          </div>
          <div className="race-track">
            <span className="race-fill" style={{ width: '100%' }} />
          </div>
        </div>

        <div className="race-row race-row--muted">
          <div className="race-row__top">
            <span className="race-row__name">1-bit Atkinson</span>
            <span className="race-row__val mono">skipped (tones)</span>
          </div>
        </div>
      </div>
    </div>
  )
}

export function ComicShowcase() {
  return (
    <section id="comics" className="sec" aria-labelledby="comics-heading">
      <div className="wrap">
        <div className="sec__head">
          <h2 id="comics-heading">
            Real comic &amp; manga output, built for E&#8209;Ink.
          </h2>
          <p>
            Combines Oklab color science, 2D frequency filtering, and local
            machine learning to produce the sharpest E&#8209;Ink output possible
            while running on your GPU at hundreds of pages per second.
          </p>
        </div>

        <div className="compare-grid">
          <article className="compare-card">
            <ImageWipe
              beforePicture={colorP47Before}
              afterPicture={colorP47After}
              beforeLabel="Raw scan · 1,334 KB"
              afterLabel="Kindle Thing · 710 KB"
              alt="Death Note Colored Vol. 1 Shinigami Realm comparing raw scan to Kindle Thing Oklab color processing"
              aspectRatio="16 / 10"
            />
            <div className="compare-card__body">
              <div className="compare-card__row">
                <h3>Adaptive Oklab color</h3>
                <span className="pill pill--green">−46.7%</span>
              </div>
              <p>
                Lifts shadows and chroma for washed-out Kaleido 3 screens while
                clamping warm hues so skin tones stay natural.
              </p>
            </div>
          </article>

          <article className="compare-card">
            <ImageWipe
              beforePicture={dn4CoverKcc}
              afterPicture={dn4CoverAfter}
              beforeLabel="KCC · Grayscale"
              afterLabel="Kindle Thing · 4:4:4 Color"
              alt="Death Note Vol. 4 cover comparing KCC grayscale output to Kindle Thing full-color 4:4:4 cover"
              aspectRatio="16 / 10"
              objectPosition="center 20%"
            />
            <div className="compare-card__body">
              <div className="compare-card__row">
                <h3>Full-color 4:4:4 covers</h3>
                <span className="pill">Per-page detect</span>
              </div>
              <p>
                Classifies each page individually so covers and color inserts on
                monochrome manga stay full 4:4:4 color on lockscreens and
                Colorsoft.
              </p>
            </div>
          </article>

          <article className="compare-card">
            <ImageWipe
              beforePicture={bwLightKcc}
              afterPicture={bwLightAfter}
              beforeLabel="KCC · 400 KB"
              afterLabel="Kindle Thing · 182 KB"
              alt="3x zoomed monochrome manga screentone comparing KCC to Kindle Thing"
              aspectRatio="16 / 10"
              pixelated
            />
            <div className="compare-card__body">
              <div className="compare-card__row">
                <h3>Pure white paper &amp; screentones (3×)</h3>
                <span className="pill pill--green">−54.5%</span>
              </div>
              <p>
                Snaps gray scan backgrounds to pure white while holding fine
                hair strokes and halftone dot patterns at less than half the
                size.
              </p>
            </div>
          </article>

          <article className="compare-card">
            <ImageWipe
              beforePicture={bwTextKcc}
              afterPicture={bwTextAfter}
              beforeLabel="KCC · 299 KB"
              afterLabel="4-bit PNG · 178 KB"
              alt="3x zoomed manga lettering comparing KCC JPEG ringing to Kindle Thing lossless 4-bit E-Ink PNG"
              aspectRatio="16 / 10"
              pixelated
            />
            <div className="compare-card__body">
              <div className="compare-card__row">
                <h3>Lossless 4-bit E&#8209;Ink lettering (3×)</h3>
                <span className="pill pill--green">−40.5%</span>
              </div>
              <p>
                16-level E&#8209;Ink PNG eliminates JPEG mosquito halos around
                Japanese furigana and Western comic lettering.
              </p>
            </div>
          </article>
        </div>

        <div className="trick-grid">
          <article className="trick-card">
            <ImageWipe
              beforePicture={rainbowBefore}
              afterPicture={rainbowAfter}
              beforeLabel="Kaleido moiré"
              afterLabel="2D FFT cleaned"
              alt="Real manga halftone crop comparing Kaleido 3 diagonal RGB moiré to clean neutral shading after 2D FFT notch filtering"
              sizes="(max-width: 768px) 92vw, 360px"
              aspectRatio="16 / 10"
              pixelated
              compact
            />
            <div className="trick-card__body">
              <h3>2D FFT rainbow eraser</h3>
              <p>
                Strips diagonal halftone frequencies that trigger green and
                magenta moiré on Colorsoft&apos;s 150 PPI RGB grid while keeping
                ink sharp.
              </p>
            </div>
          </article>

          <article className="trick-card">
            <GuidedViewMockup />
            <div className="trick-card__body">
              <h3>Guided View &amp; Virtual Panels</h3>
              <p>
                Detects manga (RTL) and comic (LTR) panel gutters on GPU and
                embeds native KFX Guided View alongside Kindle Virtual Panels.
              </p>
            </div>
          </article>

          <article className="trick-card">
            <ImageWipe
              beforePicture={upscaleBefore}
              afterPicture={upscaleAfter}
              beforeLabel="Low-res scan"
              afterLabel="Waifu2x 2×"
              alt="Death Note manga close-up comparing blocky low-resolution scan to crisp Waifu2x 2x upscaled line art"
              sizes="(max-width: 768px) 92vw, 360px"
              aspectRatio="16 / 10"
              compact
            />
            <div className="trick-card__body">
              <h3>Local 2× AI upscaling</h3>
              <p>
                Bundles ONNX Waifu2x on CoreML and DirectML to clean JPEG blocks
                and sharpen low-resolution scans under 85% screen height.
              </p>
            </div>
          </article>

          <article className="trick-card">
            <GeometryMockup />
            <div className="trick-card__body">
              <h3>Spread stitch, deskew &amp; webtoons</h3>
              <p>
                Rejoins matching half-pages into double-page spreads,
                straightens crooked scans, and slices vertical webtoons along
                blank gutters.
              </p>
            </div>
          </article>

          <article className="trick-card">
            <FormatRaceMockup />
            <div className="trick-card__body">
              <h3>Per-page compression &amp; sharp zoom</h3>
              <p>
                Tests lossless E&#8209;Ink PNG and JPEG encoders on every page
                and keeps the smallest sharp result. Splits big spreads into
                zoom tiles so pinching in stays fast and crisp.
              </p>
            </div>
          </article>

          <article className="trick-card">
            <ImageWipe
              beforePicture={edgepopBefore}
              afterPicture={edgepopAfter}
              beforeLabel="150 PPI color"
              afterLabel="300 PPI edge pop"
              alt="Death Note sunset panel comparing 150 PPI Kaleido color softness to 300 PPI monochrome-etched edge detail"
              sizes="(max-width: 768px) 92vw, 360px"
              aspectRatio="16 / 10"
              compact
            />
            <div className="trick-card__body">
              <h3>300 PPI Kaleido edge pop</h3>
              <p>
                Sharpens matching-luminance color boundaries on Kaleido 3&apos;s
                underlying 300 PPI monochrome screen so fine color art stays
                crisp.
              </p>
            </div>
          </article>
        </div>
      </div>
    </section>
  )
}
