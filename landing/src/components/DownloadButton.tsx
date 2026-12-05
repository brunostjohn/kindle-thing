import { ArrowUpRight, Check, ChevronDown, Download } from 'lucide-react'
import { useEffect, useId, useRef, useState } from 'react'
import {
  DOWNLOAD_TARGETS,
  RELEASES_URL,
  getDownloadTarget,
  type PlatformId,
} from '~/lib/downloads'

interface DownloadButtonProps {
  selectedId: PlatformId
  detectedId: PlatformId | null
  onSelect: (id: PlatformId) => void
  dropdownDirection?: 'down' | 'up'
}

export function DownloadButton({
  selectedId,
  detectedId,
  onSelect,
  dropdownDirection = 'down',
}: DownloadButtonProps) {
  const [open, setOpen] = useState(false)
  const containerRef = useRef<HTMLDivElement>(null)
  const toggleRef = useRef<HTMLButtonElement>(null)
  const menuId = useId()

  const selected = getDownloadTarget(selectedId)

  useEffect(() => {
    if (!open) return

    function handlePointerDown(event: PointerEvent) {
      if (
        containerRef.current &&
        !containerRef.current.contains(event.target as Node)
      ) {
        setOpen(false)
      }
    }

    function handleKeyDown(event: KeyboardEvent) {
      if (event.key === 'Escape') {
        setOpen(false)
        toggleRef.current?.focus()
      }
    }

    document.addEventListener('pointerdown', handlePointerDown)
    document.addEventListener('keydown', handleKeyDown)
    return () => {
      document.removeEventListener('pointerdown', handlePointerDown)
      document.removeEventListener('keydown', handleKeyDown)
    }
  }, [open])

  const isAutoDetectedSelected = detectedId !== null && detectedId === selectedId

  return (
    <div className="inline-flex flex-col items-start gap-2.5 max-w-full">
      <div ref={containerRef} className="relative inline-flex max-w-full">
        <div className="inline-flex max-w-full items-stretch rounded-[var(--radius)] bg-primary text-primary-foreground shadow-xs overflow-hidden">
          <a
            href={selected.url}
            rel="noopener"
            className="inline-flex min-w-0 items-center gap-2 px-4 py-2.5 text-sm font-medium leading-snug sm:whitespace-nowrap transition-colors hover:bg-primary-hover focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-ring"
          >
            <Download className="size-4 shrink-0" aria-hidden="true" />
            <span>
              Download for {selected.osLabel} ({selected.archLabel})
            </span>
          </a>

          <span
            aria-hidden="true"
            className="w-px self-stretch bg-primary-foreground/20"
          />

          <button
            ref={toggleRef}
            type="button"
            aria-label="Choose another OS or architecture"
            aria-expanded={open}
            aria-haspopup="menu"
            aria-controls={menuId}
            onClick={() => setOpen((prev) => !prev)}
            className="inline-flex items-center justify-center px-3 py-2.5 transition-colors hover:bg-primary-hover focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-ring cursor-pointer"
          >
            <ChevronDown
              className={`size-4 transition-transform duration-150 ${
                open ? 'rotate-180' : ''
              }`}
              aria-hidden="true"
            />
          </button>
        </div>

        {open && (
          <div
            id={menuId}
            role="menu"
            className={`absolute left-0 z-30 w-[300px] sm:w-[324px] max-w-[calc(100vw-2.5rem)] rounded-[var(--radius)] border border-border bg-background py-1 shadow-lg ${
              dropdownDirection === 'up'
                ? 'bottom-full mb-1.5'
                : 'top-full mt-1.5'
            }`}
          >
            {DOWNLOAD_TARGETS.map((target) => {
              const isSelected = target.id === selectedId
              const isDetected = target.id === detectedId
              return (
                <a
                  key={target.id}
                  href={target.url}
                  rel="noopener"
                  role="menuitem"
                  onClick={() => {
                    onSelect(target.id)
                    setOpen(false)
                  }}
                  className={`flex items-center justify-between gap-3 px-3 py-2 text-sm transition-colors hover:bg-secondary-hover focus-visible:bg-secondary-hover focus-visible:outline-none ${
                    isSelected ? 'bg-secondary font-medium' : ''
                  }`}
                >
                  <span className="flex items-center gap-2 min-w-0">
                    <span className="truncate">
                      {target.osLabel} · {target.archLabel}
                    </span>
                    {isDetected && (
                      <span className="text-[11px] font-medium text-success shrink-0">
                        Detected
                      </span>
                    )}
                  </span>

                  <span className="flex items-center gap-2 shrink-0 text-xs text-muted-foreground">
                    <span className="font-mono">{target.format}</span>
                    <span className="w-3.5 inline-flex justify-center">
                      {isSelected && (
                        <Check
                          className="size-3.5 text-foreground"
                          aria-hidden="true"
                        />
                      )}
                    </span>
                  </span>
                </a>
              )
            })}

            <div className="my-1 h-px bg-border" role="separator" />

            <a
              href={RELEASES_URL}
              target="_blank"
              rel="noreferrer"
              role="menuitem"
              onClick={() => setOpen(false)}
              className="flex items-center justify-between gap-2 px-3 py-2 text-xs text-muted-foreground transition-colors hover:bg-secondary-hover hover:text-foreground focus-visible:bg-secondary-hover focus-visible:text-foreground focus-visible:outline-none"
            >
              <span>All releases &amp; SHA-256 checksums</span>
              <ArrowUpRight className="size-3.5 shrink-0" aria-hidden="true" />
            </a>
          </div>
        )}
      </div>

      <p className="text-xs text-muted-foreground">
        <span className="font-mono">{selected.filename}</span>
        {' · '}
        {isAutoDetectedSelected
          ? 'Detected for your system'
          : 'macOS, Windows & Linux'}
      </p>
    </div>
  )
}
