// The desk's mark: the text's length and its last six characters.
export function stamp({ text }) {
  const value = String(text);
  return { stamp: `DESK-${value.length}-${value.slice(-6).toUpperCase()}` };
}
