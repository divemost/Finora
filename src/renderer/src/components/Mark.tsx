const BODY =
  'M263 975 L312 509 C328 378 435 274 563 274 H980 C951 390 902 458 800 458 H630 C508 458 432 541 411 680 L395 792 L421 690 L591 690 L555 852 C536 930 487 975 414 975 Z'
const ACCENT = 'M395 792 L411 680 C435 591 507 534 601 534 H926 C887 652 844 710 751 710 H548 C482 710 429 744 395 792 Z'

/**
 * The Finora F: the paths and colours of assets/brand/mark-dark.svg (shown on the dark theme) and mark-light.svg (light
 * theme). The viewBox is cropped to the F (263..980 x 274..975 of the kit's 1254 square); `size` is the width drawn.
 */
export function Mark({ size = 20, className }: { size?: number; className?: string }) {
  const svg = (body: string, accent: string, own: string) => (
    <svg width={size} height={(size * 701) / 717} viewBox="263 274 717 701" aria-hidden="true" className={`${own} ${className ?? ''}`}>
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
