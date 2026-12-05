export const REPO_URL = 'https://github.com/brunostjohn/kindle-thing'
export const RELEASES_URL = `${REPO_URL}/releases`
export const SPONSORS_URL = 'https://github.com/sponsors/brunostjohn'
const LATEST_DOWNLOAD_BASE = `${RELEASES_URL}/latest/download`

export type PlatformId =
  | 'macos-aarch64'
  | 'macos-amd64'
  | 'windows-amd64'
  | 'windows-aarch64'
  | 'linux-amd64'
  | 'linux-aarch64'

export interface DownloadTarget {
  id: PlatformId
  os: 'macos' | 'windows' | 'linux'
  osLabel: string
  arch: 'aarch64' | 'amd64'
  archLabel: string
  format: '.zip' | '.AppImage'
  filename: string
  url: string
}

export const DEFAULT_TARGET_ID: PlatformId = 'macos-aarch64'

export const DOWNLOAD_TARGETS: readonly DownloadTarget[] = [
  {
    id: 'macos-aarch64',
    os: 'macos',
    osLabel: 'macOS',
    arch: 'aarch64',
    archLabel: 'Apple Silicon',
    format: '.zip',
    filename: 'Kindle-Thing-macos-aarch64.zip',
    url: `${LATEST_DOWNLOAD_BASE}/Kindle-Thing-macos-aarch64.zip`,
  },
  {
    id: 'macos-amd64',
    os: 'macos',
    osLabel: 'macOS',
    arch: 'amd64',
    archLabel: 'Intel',
    format: '.zip',
    filename: 'Kindle-Thing-macos-amd64.zip',
    url: `${LATEST_DOWNLOAD_BASE}/Kindle-Thing-macos-amd64.zip`,
  },
  {
    id: 'windows-amd64',
    os: 'windows',
    osLabel: 'Windows',
    arch: 'amd64',
    archLabel: 'x64',
    format: '.zip',
    filename: 'Kindle-Thing-windows-amd64.zip',
    url: `${LATEST_DOWNLOAD_BASE}/Kindle-Thing-windows-amd64.zip`,
  },
  {
    id: 'windows-aarch64',
    os: 'windows',
    osLabel: 'Windows',
    arch: 'aarch64',
    archLabel: 'ARM64',
    format: '.zip',
    filename: 'Kindle-Thing-windows-aarch64.zip',
    url: `${LATEST_DOWNLOAD_BASE}/Kindle-Thing-windows-aarch64.zip`,
  },
  {
    id: 'linux-amd64',
    os: 'linux',
    osLabel: 'Linux',
    arch: 'amd64',
    archLabel: 'x86_64',
    format: '.AppImage',
    filename: 'Kindle-Thing-linux-amd64.AppImage',
    url: `${LATEST_DOWNLOAD_BASE}/Kindle-Thing-linux-amd64.AppImage`,
  },
  {
    id: 'linux-aarch64',
    os: 'linux',
    osLabel: 'Linux',
    arch: 'aarch64',
    archLabel: 'ARM64',
    format: '.AppImage',
    filename: 'Kindle-Thing-linux-aarch64.AppImage',
    url: `${LATEST_DOWNLOAD_BASE}/Kindle-Thing-linux-aarch64.AppImage`,
  },
] as const

export function getDownloadTarget(id: PlatformId): DownloadTarget {
  return (
    DOWNLOAD_TARGETS.find((target) => target.id === id) ?? DOWNLOAD_TARGETS[0]
  )
}

function cleanHint(value?: string | null): string {
  return (value ?? '').replaceAll('"', '').trim().toLowerCase()
}

function resolveOs(
  ua: string,
  chPlatform: string,
  platform: string,
): 'macos' | 'windows' | 'linux' | null {
  if (chPlatform) {
    if (chPlatform.includes('mac')) return 'macos'
    if (chPlatform.includes('win')) return 'windows'
    if (chPlatform === 'linux') return 'linux'
    if (
      chPlatform.includes('android') ||
      chPlatform.includes('ios') ||
      chPlatform.includes('chrome os')
    ) {
      return null
    }
  }

  if (/iphone|ipad|ipod|android/.test(ua)) {
    return null
  }

  const combined = `${platform} ${ua}`
  if (combined.includes('macintosh') || combined.includes('mac os') || platform.startsWith('mac')) {
    return 'macos'
  }
  if (combined.includes('windows') || platform.startsWith('win')) {
    return 'windows'
  }
  if (combined.includes('linux') || combined.includes('x11')) {
    return 'linux'
  }
  return null
}

function resolveArch(
  os: 'macos' | 'windows' | 'linux',
  ua: string,
  chArch: string,
  platform: string,
): 'aarch64' | 'amd64' {
  if (chArch) {
    if (chArch.includes('arm') || chArch.includes('aarch')) return 'aarch64'
    if (chArch.includes('x86') || chArch.includes('x64') || chArch.includes('amd')) {
      return 'amd64'
    }
  }

  const combined = `${platform} ${ua}`

  if (os === 'macos') {
    // Browsers freeze "Intel Mac OS X" in the UA string even on Apple Silicon,
    // so default macOS to Apple Silicon unless client hints or WebGL indicate Intel.
    return 'aarch64'
  }

  if (/\b(arm64|aarch64|armv8|woa)\b/.test(combined)) {
    return 'aarch64'
  }
  return 'amd64'
}

export function detectPlatformFromHints(input: {
  userAgent?: string | null
  chPlatform?: string | null
  chArch?: string | null
  platform?: string | null
}): PlatformId | null {
  const ua = (input.userAgent ?? '').toLowerCase()
  const chPlatform = cleanHint(input.chPlatform)
  const chArch = cleanHint(input.chArch)
  const platform = cleanHint(input.platform)

  const os = resolveOs(ua, chPlatform, platform)
  if (!os) return null

  const arch = resolveArch(os, ua, chArch, platform)
  return `${os}-${arch}`
}

interface NavigatorUAData {
  platform?: string
  mobile?: boolean
  getHighEntropyValues?: (
    hints: readonly string[],
  ) => Promise<{ architecture?: string; platform?: string }>
}

function detectMacArchViaWebGL(): 'aarch64' | 'amd64' | null {
  try {
    const canvas = document.createElement('canvas')
    const gl =
      canvas.getContext('webgl') ?? canvas.getContext('experimental-webgl')
    if (!gl || !('getParameter' in gl)) return null

    const webgl = gl as WebGLRenderingContext
    const debugInfo = webgl.getExtension('WEBGL_debug_renderer_info')
    const renderer = String(
      debugInfo
        ? webgl.getParameter(debugInfo.UNMASKED_RENDERER_WEBGL)
        : webgl.getParameter(webgl.RENDERER),
    ).toLowerCase()

    webgl.getExtension('WEBGL_lose_context')?.loseContext()

    if (!renderer) return null
    if (renderer.includes('apple')) return 'aarch64'
    if (
      renderer.includes('intel') ||
      renderer.includes('amd') ||
      renderer.includes('radeon') ||
      renderer.includes('nvidia')
    ) {
      return 'amd64'
    }
    return null
  } catch {
    return null
  }
}

export async function detectClientPlatform(): Promise<PlatformId | null> {
  if (typeof navigator === 'undefined') return null

  const ua = navigator.userAgent ?? ''
  const navPlatform = navigator.platform ?? ''

  // Catch iPadOS Safari reporting a desktop Macintosh UA.
  if (navigator.maxTouchPoints > 1 && /mac/i.test(`${navPlatform} ${ua}`)) {
    return null
  }

  const uaData = (navigator as Navigator & { userAgentData?: NavigatorUAData })
    .userAgentData

  let chPlatform = uaData?.platform ?? ''
  let chArch = ''

  if (uaData?.mobile) {
    return null
  }

  if (uaData?.getHighEntropyValues) {
    try {
      const highEntropy = await uaData.getHighEntropyValues([
        'platform',
        'architecture',
      ])
      if (highEntropy.platform) chPlatform = highEntropy.platform
      if (highEntropy.architecture) chArch = highEntropy.architecture
    } catch {
      // Ignore blocked or unsupported Client Hints and fall back below.
    }
  }

  const detected = detectPlatformFromHints({
    userAgent: ua,
    chPlatform,
    chArch,
    platform: navPlatform,
  })

  if (!detected) return null

  if (detected.startsWith('macos-') && !chArch) {
    const webglArch = detectMacArchViaWebGL()
    if (webglArch) {
      return `macos-${webglArch}`
    }
  }

  return detected
}
