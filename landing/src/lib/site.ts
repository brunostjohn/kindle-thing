export const SITE_NAME = 'Kindle Thing'
export const SITE_TITLE =
  'Kindle Thing: Convert books, PDFs, comics, and manga for your Kindle.'
export const SITE_DESCRIPTION =
  'Convert e-books, PDFs, documents, web articles, comics, and manga to Kindle KFX and manage your Kindle over USB without juggling Calibre, KCC, and Kindle Previewer. Free for macOS, Windows, and Linux.'
export const OG_IMAGE_ALT =
  'Kindle Thing: Convert e-books, PDFs, documents, web articles, comics, and manga to Kindle KFX and manage your Kindle over USB.'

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
