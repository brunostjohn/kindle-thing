export type BenchmarkDevice = 'matched' | 'colorsoft'
export type BenchmarkProfile = 'default' | 'crisp' | 'compact'

export interface BenchmarkSeries {
  outputMb: number
  elapsedSecs: number
  pagesPerSec: number
  kbPerPage: number
  deltaVsKccPct: number
  speedupVsKccX: number
}

export interface VolumeRow {
  name: string
  pages: number
  kind: 'Color' | 'B&W'
  sourceMb: number
  kccMatchedMb: number
  kccColorsoftMb: number
  ktMatched: Record<BenchmarkProfile, number>
  ktColorsoft: Record<BenchmarkProfile, number>
}

export const CORPUS_META = {
  volumes: 5,
  pages: 1566,
  sourceMb: 340.36,
  hardware: 'Apple M4 Max (16-core, Metal GPU)',
  kccLabel: 'KCC v13.0.4 --mozjpeg',
  peakPagesPerSec: 407.8,
  v05TotalSecs35Runs: 33.28,
  v05Pages35Runs: 10962,
} as const

export const BENCHMARK_SUMMARY: Record<
  BenchmarkDevice,
  {
    label: string
    kccOutputMb: number
    kccElapsedSecs: number
    kccPagesPerSec: number
    profiles: Record<BenchmarkProfile, BenchmarkSeries>
  }
> = {
  matched: {
    label: 'Paperwhite 12 (B&W) + Colorsoft (Color)',
    kccOutputMb: 442.67,
    kccElapsedSecs: 95.78,
    kccPagesPerSec: 16.4,
    profiles: {
      default: {
        outputMb: 342.87,
        elapsedSecs: 10.55,
        pagesPerSec: 148.4,
        kbPerPage: 224.2,
        deltaVsKccPct: -22.5,
        speedupVsKccX: 9.1,
      },
      crisp: {
        outputMb: 402.65,
        elapsedSecs: 9.86,
        pagesPerSec: 158.9,
        kbPerPage: 263.3,
        deltaVsKccPct: -9.0,
        speedupVsKccX: 9.7,
      },
      compact: {
        outputMb: 273.34,
        elapsedSecs: 9.78,
        pagesPerSec: 160.1,
        kbPerPage: 178.7,
        deltaVsKccPct: -38.3,
        speedupVsKccX: 9.8,
      },
    },
  },
  colorsoft: {
    label: 'All 5 volumes on Kindle Colorsoft (Kaleido 3)',
    kccOutputMb: 499.84,
    kccElapsedSecs: 102.81,
    kccPagesPerSec: 15.2,
    profiles: {
      default: {
        outputMb: 300.57,
        elapsedSecs: 11.33,
        pagesPerSec: 138.3,
        kbPerPage: 196.5,
        deltaVsKccPct: -39.9,
        speedupVsKccX: 9.1,
      },
      crisp: {
        outputMb: 379.3,
        elapsedSecs: 11.64,
        pagesPerSec: 134.5,
        kbPerPage: 248.0,
        deltaVsKccPct: -24.1,
        speedupVsKccX: 8.8,
      },
      compact: {
        outputMb: 236.53,
        elapsedSecs: 11.0,
        pagesPerSec: 142.3,
        kbPerPage: 154.7,
        deltaVsKccPct: -52.7,
        speedupVsKccX: 9.3,
      },
    },
  },
}

export const VOLUME_BREAKDOWN: readonly VolumeRow[] = [
  {
    name: 'Death Note (Colored) Vol. 1',
    pages: 107,
    kind: 'Color',
    sourceMb: 91.26,
    kccMatchedMb: 59.78,
    kccColorsoftMb: 59.78,
    ktMatched: { default: 51.08, crisp: 60.36, compact: 42.11 },
    ktColorsoft: { default: 51.08, crisp: 60.36, compact: 42.11 },
  },
  {
    name: 'Death Note Vol. 3',
    pages: 559,
    kind: 'B&W',
    sourceMb: 105.02,
    kccMatchedMb: 161.44,
    kccColorsoftMb: 185.36,
    ktMatched: { default: 122.24, crisp: 142.36, compact: 97.14 },
    ktColorsoft: { default: 104.69, crisp: 133.2, compact: 81.49 },
  },
  {
    name: 'Death Note Vol. 4',
    pages: 227,
    kind: 'B&W',
    sourceMb: 44.48,
    kccMatchedMb: 67.82,
    kccColorsoftMb: 77.67,
    ktMatched: { default: 51.45, crisp: 61.33, compact: 40.52 },
    ktColorsoft: { default: 43.75, crisp: 56.71, compact: 33.92 },
  },
  {
    name: 'Death Note Vol. 5',
    pages: 217,
    kind: 'B&W',
    sourceMb: 43.0,
    kccMatchedMb: 66.02,
    kccColorsoftMb: 75.61,
    ktMatched: { default: 49.95, crisp: 59.79, compact: 39.29 },
    ktColorsoft: { default: 42.29, crisp: 55.0, compact: 32.73 },
  },
  {
    name: 'Fullmetal Alchemist Vol. 1',
    pages: 456,
    kind: 'B&W',
    sourceMb: 56.6,
    kccMatchedMb: 87.62,
    kccColorsoftMb: 101.43,
    ktMatched: { default: 68.15, crisp: 78.81, compact: 54.28 },
    ktColorsoft: { default: 58.75, crisp: 74.02, compact: 46.27 },
  },
] as const
