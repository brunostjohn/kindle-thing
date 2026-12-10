export const SITE_NAME = 'Kindle Thing'
export const SITE_TITLE =
  'Kindle Thing: Drag & drop books, comics, and manga onto your Kindle'
export const SITE_DESCRIPTION =
  'Skip Calibre, KCC, and Kindle Previewer. Convert up to 400 pages/sec on your GPU with Kaleido 3 color calibration, Guided View panels, AI upscaling, and smaller native KFX files.'
export const OG_IMAGE_ALT =
  'Kindle Thing desktop app showing Death Note Vol. 4, Dune, and Designing Data-Intensive Applications queued for native KFX conversion.'

function normalizeOrigin(raw: string): string {
  const trimmed = raw.trim().replace(/\/+$/, '')
  if (/^https?:\/\//i.test(trimmed)) return trimmed
  return `https://${trimmed}`
}

export function resolveSiteOrigin(request: Request): string {
  const envUrl =
    process.env.SITE_URL ||
    process.env.VERCEL_PROJECT_PRODUCTION_URL ||
    process.env.VERCEL_URL
  if (envUrl) {
    return normalizeOrigin(envUrl)
  }

  const forwardedHost = request.headers.get('x-forwarded-host')
  if (forwardedHost) {
    const proto = request.headers.get('x-forwarded-proto') || 'https'
    return `${proto}://${forwardedHost}`.replace(/\/+$/, '')
  }

  return new URL(request.url).origin
}
