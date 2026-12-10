import { useState } from 'react'
import {
  BENCHMARK_SUMMARY,
  type BenchmarkDevice,
  type BenchmarkProfile,
  CORPUS_META,
  VOLUME_BREAKDOWN,
} from '~/lib/benchmarks'

const PROFILES: Record<BenchmarkProfile, string> = {
  default: 'Default',
  crisp: 'Crisp',
  compact: 'Compact',
}

const V05_AVG_PPS = Number(
  (CORPUS_META.v05Pages35Runs / CORPUS_META.v05TotalSecs35Runs).toFixed(1),
)

export function BenchmarkSection() {
  const [device, setDevice] = useState<BenchmarkDevice>('colorsoft')
  const [profile, setProfile] = useState<BenchmarkProfile>('compact')

  const group = BENCHMARK_SUMMARY[device]
  const current = group.profiles[profile]
  const sizeRatioPct = Math.round((current.outputMb / group.kccOutputMb) * 100)
  const kccSpeedPct = Math.max(
    4,
    Math.round((group.kccPagesPerSec / CORPUS_META.peakPagesPerSec) * 100),
  )
  const avgSpeedPct = Math.round(
    (V05_AVG_PPS / CORPUS_META.peakPagesPerSec) * 100,
  )
  const speedupX = (V05_AVG_PPS / group.kccPagesPerSec).toFixed(1)

  return (
    <section
      id="benchmarks"
      className="sec"
      aria-labelledby="benchmarks-heading"
    >
      <div className="wrap">
        <div className="bench__head">
          <div>
            <h2 id="benchmarks-heading">Benchmarked against KCC.</h2>
            <p className="bench__sub">
              5 volumes ({CORPUS_META.pages.toLocaleString()} pages, 340 MB
              CBZs) · Apple M4 Max Metal GPU
            </p>
          </div>

          <div className="bench__controls">
            <fieldset className="seg" aria-label="Target Kindle">
              <button
                type="button"
                className={`seg__btn${device === 'matched' ? ' is-active' : ''}`}
                aria-pressed={device === 'matched'}
                onClick={() => setDevice('matched')}
              >
                PW12 + Colorsoft
              </button>
              <button
                type="button"
                className={`seg__btn${device === 'colorsoft' ? ' is-active' : ''}`}
                aria-pressed={device === 'colorsoft'}
                onClick={() => setDevice('colorsoft')}
              >
                All Colorsoft
              </button>
            </fieldset>

            <fieldset className="seg" aria-label="Compression profile">
              {(['default', 'crisp', 'compact'] as const).map((key) => (
                <button
                  key={key}
                  type="button"
                  className={`seg__btn${profile === key ? ' is-active' : ''}`}
                  aria-pressed={profile === key}
                  onClick={() => setProfile(key)}
                >
                  {PROFILES[key]}
                </button>
              ))}
            </fieldset>
          </div>
        </div>

        <div className="bench__grid">
          <div className="bench-bars">
            <div className="bench-block">
              <div className="bench-block__title">
                Total KFX output ({PROFILES[profile]})
              </div>

              <div className="bar-item">
                <div className="bar-item__meta">
                  <span>{CORPUS_META.kccLabel}</span>
                  <span className="mono">
                    {group.kccOutputMb.toFixed(1)} MB
                  </span>
                </div>
                <div className="bar-track">
                  <span
                    className="bar-fill bar-fill--kcc"
                    style={{ width: '100%' }}
                  />
                </div>
              </div>

              <div className="bar-item">
                <div className="bar-item__meta">
                  <span>Kindle Thing ({PROFILES[profile]})</span>
                  <span className="mono bar-win">
                    {current.outputMb.toFixed(1)} MB (
                    {current.deltaVsKccPct.toFixed(1)}%)
                  </span>
                </div>
                <div className="bar-track">
                  <span
                    className="bar-fill bar-fill--kt"
                    style={{ width: `${sizeRatioPct}%` }}
                  />
                </div>
              </div>
            </div>

            <div className="bench-block">
              <div className="bench-block__title">
                Conversion speed (Metal UMA + NEON SIMD)
              </div>

              <div className="bar-item">
                <div className="bar-item__meta">
                  <span>{CORPUS_META.kccLabel}</span>
                  <span className="mono">
                    {group.kccPagesPerSec.toFixed(1)} p/s
                  </span>
                </div>
                <div className="bar-track">
                  <span
                    className="bar-fill bar-fill--kcc"
                    style={{ width: `${kccSpeedPct}%` }}
                  />
                </div>
              </div>

              <div className="bar-item">
                <div className="bar-item__meta">
                  <span>Kindle Thing v0.5 avg (35 runs)</span>
                  <span className="mono bar-win">
                    {V05_AVG_PPS} p/s ({speedupX}×)
                  </span>
                </div>
                <div className="bar-track">
                  <span
                    className="bar-fill bar-fill--kt"
                    style={{ width: `${avgSpeedPct}%` }}
                  />
                </div>
              </div>

              <div className="bar-item">
                <div className="bar-item__meta">
                  <span>Kindle Thing v0.5 peak burst</span>
                  <span className="mono bar-accent">
                    {CORPUS_META.peakPagesPerSec} p/s
                  </span>
                </div>
                <div className="bar-track">
                  <span
                    className="bar-fill bar-fill--peak"
                    style={{ width: '100%' }}
                  />
                </div>
              </div>
            </div>
          </div>

          <div className="bench-table-box">
            <table className="bench-table">
              <thead>
                <tr>
                  <th scope="col">Volume</th>
                  <th scope="col" className="num">
                    KCC
                  </th>
                  <th scope="col" className="num">
                    KT ({PROFILES[profile]})
                  </th>
                  <th scope="col" className="num">
                    Saved
                  </th>
                </tr>
              </thead>
              <tbody>
                {VOLUME_BREAKDOWN.map((row) => {
                  const kccMb =
                    device === 'matched' ? row.kccMatchedMb : row.kccColorsoftMb
                  const ktMb =
                    device === 'matched'
                      ? row.ktMatched[profile]
                      : row.ktColorsoft[profile]
                  const deltaPct = ((ktMb - kccMb) / kccMb) * 100

                  return (
                    <tr key={row.name}>
                      <th scope="row">
                        <span>{row.name}</span>
                        <span className="bench-table__pages">
                          {row.pages}p · {row.kind}
                        </span>
                      </th>
                      <td className="num mono">{kccMb.toFixed(1)} MB</td>
                      <td className="num mono">{ktMb.toFixed(1)} MB</td>
                      <td
                        className={`num mono${deltaPct < 0 ? ' bar-win' : ' bar-accent'}`}
                      >
                        {deltaPct > 0 ? '+' : ''}
                        {deltaPct.toFixed(1)}%
                      </td>
                    </tr>
                  )
                })}
              </tbody>
            </table>
          </div>
        </div>
      </div>
    </section>
  )
}
