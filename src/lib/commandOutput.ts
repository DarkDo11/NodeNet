/** Keep the most recent output while retaining complete UTF-16 characters. */
export function appendCommandOutput(current: string, chunk: string, limit = 256_000): string {
  const text = current + chunk;
  if (text.length <= limit) return text;
  let start = text.length - Math.max(0, limit);
  const first = text.charCodeAt(start);
  if (first >= 0xdc00 && first <= 0xdfff) start += 1;
  return text.slice(start);
}
