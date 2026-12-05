export function BrandIcon({ className = 'size-6' }: { className?: string }) {
  return (
    <svg
      xmlns="http://www.w3.org/2000/svg"
      viewBox="64 64 896 896"
      className={className}
      aria-hidden="true"
    >
      <rect
        x="64"
        y="64"
        width="896"
        height="896"
        rx="202"
        fill="#18181b"
        stroke="currentColor"
        strokeOpacity="0.14"
        strokeWidth="20"
      />
      <path
        d="M274 274h200c32 0 51 20 51 45v427c-24-29-51-39-85-39H274z"
        fill="#fafafa"
      />
      <path
        d="M750 274H550c-32 0-51 20-51 45v427c24-29 51-39 85-39h166z"
        fill="#e4e4e7"
      />
      <path d="M499 320v413" stroke="#18181b" strokeWidth="18" />
      <path d="M646 274v181l-40-29-40 29V274z" fill="#cba56a" />
    </svg>
  )
}
