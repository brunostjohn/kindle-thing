import {
  createContext,
  type ReactNode,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react'
import {
  DEFAULT_TARGET_ID,
  detectClientPlatform,
  type PlatformId,
} from '~/lib/downloads'

interface DownloadContextValue {
  selectedId: PlatformId
  detectedId: PlatformId | null
  selectTarget: (id: PlatformId) => void
}

const DownloadContext = createContext<DownloadContextValue>({
  selectedId: DEFAULT_TARGET_ID,
  detectedId: null,
  selectTarget: () => {},
})

export function DownloadProvider({
  initialDetectedId,
  children,
}: {
  initialDetectedId: PlatformId | null
  children: ReactNode
}) {
  const [detectedId, setDetectedId] = useState<PlatformId | null>(
    initialDetectedId,
  )
  const [selectedId, setSelectedId] = useState<PlatformId>(
    initialDetectedId ?? DEFAULT_TARGET_ID,
  )
  const userOverrodeRef = useRef(false)

  useEffect(() => {
    let active = true
    void detectClientPlatform().then((resolved) => {
      if (!active) return
      setDetectedId(resolved)
      if (!userOverrodeRef.current && resolved) {
        setSelectedId(resolved)
      }
    })
    return () => {
      active = false
    }
  }, [])

  const value = useMemo<DownloadContextValue>(
    () => ({
      selectedId,
      detectedId,
      selectTarget: (id) => {
        userOverrodeRef.current = true
        setSelectedId(id)
      },
    }),
    [selectedId, detectedId],
  )

  return (
    <DownloadContext.Provider value={value}>
      {children}
    </DownloadContext.Provider>
  )
}

export function useDownload() {
  return useContext(DownloadContext)
}
