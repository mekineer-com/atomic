export function MemoryDay({ type, value, onChange, disabled }: {
  type: string | null;
  value: string;
  onChange: (day: string) => void;
  disabled: boolean;
}) {
  if (!type || !['episode', 'profile', 'social', 'knowledge', 'behavior'].includes(type)) {
    return value ? <time>{value}</time> : null;
  }
  return (
    <label className="inline-flex items-center gap-2 text-xs text-[var(--color-text-secondary)]">
      Happened on
      <input type="date" value={value} disabled={disabled} onChange={e => onChange(e.target.value)}
        className="rounded border border-[var(--color-border)] bg-[var(--color-bg-main)] px-2 py-1 text-[var(--color-text-primary)]" />
    </label>
  );
}
