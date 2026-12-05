import { tanstackStart } from '@tanstack/react-start/plugin/vite'
import viteReact from '@vitejs/plugin-react'
import { nitro } from 'nitro/vite'
import { defineConfig } from 'vite'
import { imagetools } from 'vite-imagetools'

const DEFAULT_WIDTH_LADDER = [320, 640, 960, 1280, 1680]
const MAX_DEFAULT_WIDTH = 1680

export default defineConfig({
  resolve: {
    tsconfigPaths: true,
  },
  plugins: [
    imagetools({
      async defaultDirectives(url, metadata) {
        if (!url.searchParams.has('enhanced')) {
          return new URLSearchParams()
        }

        const params = new URLSearchParams(url.searchParams)
        params.delete('enhanced')

        const meta = await metadata()
        const maxWidth = meta.width ?? MAX_DEFAULT_WIDTH

        if (!params.has('w')) {
          const widths = DEFAULT_WIDTH_LADDER.filter((w) => w < maxWidth)
          widths.push(Math.min(maxWidth, MAX_DEFAULT_WIDTH))
          params.set('w', widths.join(';'))
        }

        if (!params.has('format')) {
          const fallback = meta.format === 'jpeg' ? 'jpg' : 'png'
          params.set('format', `avif;webp;${fallback}`)
        }

        if (!params.has('as')) {
          params.set('as', 'picture')
        }

        return params
      },
    }),
    tanstackStart(),
    nitro(),
    viteReact(),
  ],
})
