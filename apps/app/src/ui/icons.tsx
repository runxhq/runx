/* The app's icons: 16-unit strokes in the text's colour, drawn from fixed
   markup the app owns. */

/** A lock: what a key opens, and what a run's setup asks for. */
const LOCK = '<path d="M5 7V5a3 3 0 0 1 6 0v2"/><rect x="3" y="7" width="10" height="6.5" rx="1.6"/>';

const ICON: Record<string, string> = {
  message: '<rect x="2" y="3.5" width="12" height="9" rx="1.6"/><path d="m2.6 5 5.4 4 5.4-4"/>',
  command: '<path d="m3 5 3 3-3 3M8.5 11.5H13"/>',
  change: '<path d="M8 2.5v5M5.5 5h5M5.5 12h5"/>',
  purchase: '<rect x="2" y="4" width="12" height="8.5" rx="1.6"/><path d="M2 7h12M4.5 10H7"/>',
  question: '<circle cx="8" cy="8" r="5.8"/><path d="M6.3 6.5a1.8 1.8 0 1 1 2.6 1.6c-.6.3-.9.7-.9 1.3"/><path d="M8 11.4v.1"/>',
  retry: '<path d="M13 8a5 5 0 1 1-1.5-3.6M13 2.6v2.6h-2.6"/>',
  proposal: '<path d="M3 13.5h10M4.2 10.8 10.6 4.4l1.6 1.6-6.4 6.4-2 .4z"/>',
  document: '<path d="M4 2.5h5.5L12 5v8.5H4z"/><path d="M6 8h4M6 10.5h4"/>',
  table: '<rect x="2.5" y="3" width="11" height="10" rx="1.4"/><path d="M2.5 6.5h11M2.5 9.8h11M6.5 6.5V13"/>',
  failing: '<path d="M8 2.6 14 13H2z"/><path d="M8 6.6v3M8 11.3v.1"/>',
  overdue: '<circle cx="8" cy="8" r="5.8"/><path d="M8 4.8V8l2.2 1.4"/>',
  changed: '<path d="M2.5 8.5 6 12l7.5-8"/>',
  next: '<circle cx="8" cy="8" r="5.8" stroke-dasharray="2.2 2.2"/><path d="M8 5v3l2 1.2"/>',
  run: '<path d="M5 3.5v9l7-4.5z"/>',
  today: '<circle cx="8" cy="8" r="3"/><path d="M8 1.6v1.6M8 12.8v1.6M1.6 8h1.6M12.8 8h1.6M3.5 3.5l1.1 1.1M11.4 11.4l1.1 1.1M3.5 12.5l1.1-1.1M11.4 4.6l1.1-1.1"/>',
  loops: '<path d="M3 7.5A5 5 0 0 1 12 5M13 8.5A5 5 0 0 1 4 11M12.2 2.4V5H9.6M3.8 13.6V11h2.6"/>',
  skills: '<rect x="2.5" y="2.5" width="4.5" height="4.5" rx="1.1"/><rect x="9" y="2.5" width="4.5" height="4.5" rx="1.1"/><rect x="2.5" y="9" width="4.5" height="4.5" rx="1.1"/><rect x="9" y="9" width="4.5" height="4.5" rx="1.1"/>',
  memory: '<path d="M4.5 2.5h7v11L8 11l-3.5 2.5z"/>',
  views: '<path d="M2.5 13.5h11"/><path d="M4.5 11V8.5M8 11V4.5M11.5 11V6.5"/>',
  settings: '<path d="M2.5 5h5.5M11.5 5h2M2.5 11h2M8 11h5.5"/><circle cx="9.8" cy="5" r="1.6"/><circle cx="6.2" cy="11" r="1.6"/>',
  plus: '<path d="M8 3v10M3 8h10"/>',
  stop: '<rect x="4" y="4" width="8" height="8" rx="1.4"/>',
  arrow: '<path d="M3 8h9M8.5 4.5 12 8l-3.5 3.5"/>',
  chevron: '<path d="m6 4 4 4-4 4"/>',
  up: '<path d="M8 12.5V3.5M4.5 7 8 3.5 11.5 7"/>',
  search: '<circle cx="7" cy="7" r="3.8"/><path d="m10 10 3 3"/>',
  key: LOCK,
  setup: LOCK,
  check: '<path d="M3 8.5 6.5 12 13 4.5"/>',
  cross: '<path d="m4.2 4.2 7.6 7.6M11.8 4.2l-7.6 7.6"/>',
  moon: '<path d="M8 2a4 4 0 0 0 6 6 6 6 0 1 1-6-6z"/>',
  history: '<path d="M3 8a5 5 0 1 0 1.5-3.6M3 2.6v2.6h2.6M8 5.3V8l1.9 1.1"/>',
};

export function Icon({ name, cls = "ic" }: { readonly name: string; readonly cls?: string }) {
  return <svg class={cls} viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" dangerouslySetInnerHTML={{ __html: ICON[name] ?? "" }} />;
}
