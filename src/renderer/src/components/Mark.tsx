const BODY =
  'M216 800 L256 416 C268 302 356 225 465 225 H804 C780 324 738 376 654 376 H514 C414 376 350 450 332 550 L327 648 C367 605 420 583 482 583 L458 694 C441 762 397 800 337 800 Z'
const ACCENT = 'M327 648 C335 518 402 438 494 438 H760 C730 530 686 583 615 583 H455 C399 583 354 609 327 648 Z'

/**
 * The Finora F: the paths and colours of assets/brand/mark-dark.svg (shown on the dark theme) and mark-light.svg (light
 * theme). The viewBox is cropped to the F (216..804 x 225..800 of the kit's 1024 square); `size` is the width drawn.
 */
export function Mark({ size = 20, className }: { size?: number; className?: string }) {
  const svg = (body: string, accent: string, own: string) => (
    <svg width={size} height={(size * 575) / 588} viewBox="216 225 588 575" aria-hidden="true" className={`${own} ${className ?? ''}`}>
      <path fill={body} d={BODY} />
      <path fill={accent} d={ACCENT} />
    </svg>
  )
  return (
    <>
      {svg('#063B32', '#39966A', 'dark:hidden')}
      {svg('#F8F4E8', '#94D5A5', 'hidden dark:block')}
    </>
  )
}
