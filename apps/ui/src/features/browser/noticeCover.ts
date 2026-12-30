/**
 * Whether a notice card (a tool approval, the connection, a new device, WSL), floating over the pane
 * (`.q-notice-float`), meets where a native page is drawn: the page would
 * draw over the card's buttons, so it is hidden while they meet. Only the
 * part of a card inside its scrolling float counts.
 */
export function noticeOverPage(page: {
  x: number;
  y: number;
  width: number;
  height: number;
}): boolean {
  const right = page.x + page.width;
  const bottom = page.y + page.height;
  for (const card of document.querySelectorAll(".q-notice-float > *")) {
    const r = card.getBoundingClientRect();
    const clip = card.parentElement?.getBoundingClientRect() ?? r;
    const left = Math.max(r.left, clip.left);
    const top = Math.max(r.top, clip.top);
    const cardRight = Math.min(r.right, clip.right);
    const cardBottom = Math.min(r.bottom, clip.bottom);
    if (cardRight - left < 1 || cardBottom - top < 1) continue;
    if (left < right && cardRight > page.x && top < bottom && cardBottom > page.y) return true;
  }
  return false;
}
