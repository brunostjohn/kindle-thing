import appWindowDark from '~/assets/app-window-dark.png?w=960;1920&enhanced'
import { EnhancedImg } from '~/components/EnhancedImg'

export function AppScreenshot() {
  return (
    <div className="app-shot">
      <EnhancedImg
        picture={appWindowDark}
        alt="Kindle Thing desktop app showing a conversion queue with Death Note Vol. 4, Dune, Designing Data-Intensive Applications, and Death Note Colored Vol. 1"
        sizes="(max-width: 768px) 94vw, 960px"
        fetchPriority="high"
        className="app-shot__img"
      />
    </div>
  )
}
