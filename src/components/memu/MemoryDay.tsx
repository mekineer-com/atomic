const memoryTypes = ['episode', 'profile', 'social', 'knowledge', 'behavior'];

export function MemorySource({ memory }: { memory: { source_role?: string | null; speaker_label?: string | null } }) {
  return <span>Source: {[memory.source_role, memory.speaker_label].filter(Boolean).join(' / ') || 'unknown'}</span>;
}

export function MemoryType({ value, onChange, disabled }: {
  value: string;
  onChange: (type: string) => void;
  disabled: boolean;
}) {
  if (!memoryTypes.includes(value)) return <span>{value}</span>;
  return (
    <select aria-label="Memory type" value={value} disabled={disabled} onChange={e => onChange(e.target.value)}
      className="rounded-full border border-[var(--color-border)] bg-[var(--color-bg-main)] px-2 py-0.5 text-xs text-[var(--color-text-primary)]">
      {memoryTypes.map(type => <option key={type} value={type}>{type}</option>)}
    </select>
  );
}

export function MemoryDay({ type, value, onChange, disabled }: {
  type: string | null;
  value: string;
  onChange: (day: string) => void;
  disabled: boolean;
}) {
  if (!type || !memoryTypes.includes(type)) {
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
