import {
  type KeyboardEvent as ReactKeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  useRef,
  useState,
} from 'react'
import type { Picture } from 'vite-imagetools'
import { EnhancedImg } from '~/components/EnhancedImg'

interface ImageWipeProps {
  beforePicture: Picture
  afterPicture: Picture
  beforeLabel: string
  afterLabel: string
  alt: string
  sizes?: string
  pixelated?: boolean
  compact?: boolean
  aspectRatio?: string
  initialSplit?: number
  objectPosition?: string
}

export function ImageWipe({
  beforePicture,
  afterPicture,
  beforeLabel,
  afterLabel,
  alt,
  sizes = '(max-width: 768px) 92vw, 560px',
  pixelated = false,
  compact = false,
  aspectRatio = '16 / 10',
  initialSplit = 50,
  objectPosition = 'center center',
}: ImageWipeProps) {
  const [split, setSplit] = useState(initialSplit)
  const containerRef = useRef<HTMLDivElement>(null)
  const draggingRef = useRef(false)

  function updateFromClientX(clientX: number) {
    const el = containerRef.current
    if (!el) return
    const rect = el.getBoundingClientRect()
    if (rect.width <= 0) return
    const pct = ((clientX - rect.left) / rect.width) * 100
    setSplit(Math.max(6, Math.min(94, pct)))
  }

  function onPointerDown(event: ReactPointerEvent<HTMLDivElement>) {
    if (event.pointerType !== 'mouse') {
      draggingRef.current = true
      event.currentTarget.setPointerCapture(event.pointerId)
    }
    updateFromClientX(event.clientX)
  }

  function onPointerMove(event: ReactPointerEvent<HTMLDivElement>) {
    if (event.pointerType !== 'mouse' && !draggingRef.current) return
    updateFromClientX(event.clientX)
  }

  function onPointerUp(event: ReactPointerEvent<HTMLDivElement>) {
    draggingRef.current = false
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId)
    }
  }

  function onHandleKeyDown(event: ReactKeyboardEvent<HTMLButtonElement>) {
    const step = event.shiftKey ? 10 : 4
    if (event.key === 'ArrowLeft') {
      event.preventDefault()
      setSplit((prev) => Math.max(6, prev - step))
    } else if (event.key === 'ArrowRight') {
      event.preventDefault()
      setSplit((prev) => Math.min(94, prev + step))
    } else if (event.key === 'Home') {
      event.preventDefault()
      setSplit(6)
    } else if (event.key === 'End') {
      event.preventDefault()
      setSplit(94)
    }
  }

  const imgClass = pixelated ? 'wipe__img wipe__img--pixel' : 'wipe__img'

  return (
    <div
      ref={containerRef}
      className={`wipe${compact ? ' wipe--compact' : ''}`}
      style={{ aspectRatio }}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={onPointerUp}
      onPointerCancel={onPointerUp}
    >
      <div className="wipe__layer">
        <EnhancedImg
          picture={afterPicture}
          alt={alt}
          sizes={sizes}
          loading="lazy"
          className={imgClass}
          style={{ objectPosition }}
        />
      </div>

      <div
        className="wipe__layer wipe__layer--before"
        style={{ clipPath: `inset(0 ${100 - split}% 0 0)` }}
        aria-hidden="true"
      >
        <EnhancedImg
          picture={beforePicture}
          alt=""
          sizes={sizes}
          loading="lazy"
          className={imgClass}
          style={{ objectPosition }}
        />
      </div>

      <div className="wipe__divider" style={{ left: `${split}%` }}>
        <button
          type="button"
          role="slider"
          aria-label={`Compare ${beforeLabel} and ${afterLabel}`}
          aria-valuemin={6}
          aria-valuemax={94}
          aria-valuenow={Math.round(split)}
          className="wipe__handle"
          onKeyDown={onHandleKeyDown}
        >
          <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
            <path
              d="M5.5 4.5 2.5 8l3 3.5M10.5 4.5l3 3.5-3 3.5"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.6"
              strokeLinecap="round"
              strokeLinejoin="round"
            />
          </svg>
        </button>
      </div>

      <span className="wipe__tag wipe__tag--left" aria-hidden="true">
        {beforeLabel}
      </span>
      <span className="wipe__tag wipe__tag--right" aria-hidden="true">
        {afterLabel}
      </span>
    </div>
  )
}
