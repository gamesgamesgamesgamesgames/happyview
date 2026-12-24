/** Monaco's themes take six-digit hex only, and a built stylesheet's tokens can be minified to three. */
export function sixDigitHex(color: string, fallback: string): string {
  const short = /^#([0-9a-f])([0-9a-f])([0-9a-f])$/i.exec(color);
  if (short) return `#${short[1]}${short[1]}${short[2]}${short[2]}${short[3]}${short[3]}`;
  return /^#[0-9a-f]{6}$/i.test(color) ? color : fallback;
}
