import type { ImgHTMLAttributes } from 'react'
import type { Picture } from 'vite-imagetools'

interface EnhancedImgProps
  extends Omit<ImgHTMLAttributes<HTMLImageElement>, 'src' | 'srcSet'> {
  picture: Picture
  alt: string
  sizes?: string
  pictureClassName?: string
}

export function EnhancedImg({
  picture,
  alt,
  sizes,
  width,
  height,
  decoding = 'async',
  pictureClassName,
  ...imgProps
}: EnhancedImgProps) {
  return (
    <picture className={pictureClassName}>
      {Object.entries(picture.sources).map(([format, srcSet]) => (
        <source
          key={format}
          srcSet={srcSet}
          type={`image/${format}`}
          sizes={sizes}
        />
      ))}
      <img
        src={picture.img.src}
        width={width ?? picture.img.w}
        height={height ?? picture.img.h}
        alt={alt}
        decoding={decoding}
        {...imgProps}
      />
    </picture>
  )
}
