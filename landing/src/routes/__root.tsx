import {
  createRootRoute,
  HeadContent,
  Outlet,
  Scripts,
} from '@tanstack/react-router'
import { createServerFn } from '@tanstack/react-start'
import { getRequest } from '@tanstack/react-start/server'
import { Analytics } from '@vercel/analytics/react'
import { SpeedInsights } from '@vercel/speed-insights/react'
import type { ReactNode } from 'react'
import { REPO_URL } from '~/lib/downloads'
import {
  OG_IMAGE_ALT,
  resolveSiteOrigin,
  SITE_DESCRIPTION,
  SITE_NAME,
  SITE_TITLE,
} from '~/lib/site'
import appCss from '~/styles.css?url'

const getSiteOrigin = createServerFn({ method: 'GET' }).handler(() => {
  return resolveSiteOrigin(getRequest())
})

export const Route = createRootRoute({
  loader: () => getSiteOrigin(),
  head: ({ loaderData }) => {
    const origin = loaderData ?? ''
    const canonicalUrl = origin ? `${origin}/` : '/'
    const ogImageUrl = origin ? `${origin}/og.png` : '/og.png'

    const jsonLd = {
      '@context': 'https://schema.org',
      '@type': 'SoftwareApplication',
      name: SITE_NAME,
      description: SITE_DESCRIPTION,
      applicationCategory: 'UtilitiesApplication',
      operatingSystem: 'macOS, Windows, Linux',
      url: canonicalUrl,
      image: ogImageUrl,
      license: 'https://www.gnu.org/licenses/gpl-3.0.en.html',
      isAccessibleForFree: true,
      offers: {
        '@type': 'Offer',
        price: '0',
        priceCurrency: 'USD',
      },
      author: {
        '@type': 'Person',
        name: 'Bruno St John',
        url: 'https://x.com/brunostjohn',
      },
      downloadUrl: `${REPO_URL}/releases`,
    }

    return {
      meta: [
        { charSet: 'utf-8' },
        {
          name: 'viewport',
          content: 'width=device-width, initial-scale=1, viewport-fit=cover',
        },
        { name: 'page-type', content: 'software' },
        { name: 'site-kind', content: 'software' },
        { title: SITE_TITLE },
        { name: 'description', content: SITE_DESCRIPTION },
        { name: 'application-name', content: SITE_NAME },
        { name: 'author', content: 'Bruno St John' },
        {
          name: 'keywords',
          content:
            'Kindle, KFX, e-books, EPUB, PDF, DOCX, Markdown, MOBI, AZW3, comics, manga, CBZ, CBR, CB7, Guided View, webtoons, Kindle Colorsoft, X-Ray, Word Wise, Calibre, custom fonts, My Clippings, USB MTP, macOS, Windows, Linux',
        },
        { name: 'robots', content: 'index, follow' },
        { name: 'color-scheme', content: 'light dark' },
        {
          name: 'theme-color',
          content: '#fafafa',
          media: '(prefers-color-scheme: light)',
        },
        {
          name: 'theme-color',
          content: '#141416',
          media: '(prefers-color-scheme: dark)',
        },
        { property: 'og:type', content: 'website' },
        { property: 'og:site_name', content: SITE_NAME },
        { property: 'og:locale', content: 'en_US' },
        { property: 'og:url', content: canonicalUrl },
        { property: 'og:title', content: SITE_TITLE },
        { property: 'og:description', content: SITE_DESCRIPTION },
        { property: 'og:image', content: ogImageUrl },
        { property: 'og:image:type', content: 'image/png' },
        { property: 'og:image:width', content: '1200' },
        { property: 'og:image:height', content: '630' },
        { property: 'og:image:alt', content: OG_IMAGE_ALT },
        { name: 'twitter:card', content: 'summary_large_image' },
        { name: 'twitter:creator', content: '@brunostjohn' },
        { name: 'twitter:title', content: SITE_TITLE },
        { name: 'twitter:description', content: SITE_DESCRIPTION },
        { name: 'twitter:image', content: ogImageUrl },
        { name: 'twitter:image:alt', content: OG_IMAGE_ALT },
      ],
      links: [
        { rel: 'canonical', href: canonicalUrl },
        { rel: 'sitemap', type: 'application/xml', href: '/sitemap.xml' },
        { rel: 'preconnect', href: 'https://fonts.googleapis.com' },
        {
          rel: 'preconnect',
          href: 'https://fonts.gstatic.com',
          crossOrigin: 'anonymous',
        },
        {
          rel: 'stylesheet',
          href: 'https://fonts.googleapis.com/css2?family=Instrument+Sans:wght@400;500;600&family=DM+Mono:wght@400;500&display=swap',
        },
        { rel: 'stylesheet', href: appCss },
        {
          rel: 'icon',
          href: '/favicon.png',
          type: 'image/png',
          sizes: '64x64',
        },
        {
          rel: 'apple-touch-icon',
          href: '/apple-touch-icon.png',
          sizes: '180x180',
        },
      ],
      scripts: [
        {
          type: 'application/ld+json',
          children: JSON.stringify(jsonLd),
        },
      ],
    }
  },
  component: RootComponent,
})

function RootComponent() {
  return (
    <RootDocument>
      <Outlet />
    </RootDocument>
  )
}

function RootDocument({ children }: Readonly<{ children: ReactNode }>) {
  return (
    <html lang="en" data-type="software">
      <head>
        <HeadContent />
      </head>
      <body>
        {children}
        <Analytics />
        <SpeedInsights />
        <Scripts />
      </body>
    </html>
  )
}
