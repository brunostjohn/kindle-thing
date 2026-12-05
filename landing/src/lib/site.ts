export const SITE_NAME = 'Kindle Thing'
export const SITE_TITLE =
  'Kindle Thing: Drag and drop e-books, comics, and manga onto your Kindle.'
export const SITE_DESCRIPTION =
  'Drag and drop e-books, comics, and manga straight onto your Kindle over USB without juggling Calibre, KCC, and Kindle Previewer. Free for macOS, Windows, and Linux.'
export const OG_IMAGE_ALT =
  'Kindle Thing: Drag and drop e-books, comics, and manga straight onto your Kindle without juggling Calibre, KCC, and Kindle Previewer.'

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
