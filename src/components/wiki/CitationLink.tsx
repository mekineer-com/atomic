interface CitationLinkProps {
  index: number;
  memoryRef?: number | null;
  onClick: (event: React.MouseEvent<HTMLButtonElement>) => void;
}

export function citationLabel(index: number, memoryRef?: number | null): string {
  return memoryRef == null ? String(index) : `M${memoryRef}`;
}

// Wiki, briefings, findings and chat share the same inline citation style.
export function CitationLink({ index, memoryRef, onClick }: CitationLinkProps) {
  return (
    <sup>
      <button
        onClick={onClick}
        className="text-[var(--color-text-primary)] hover:text-[var(--color-accent-light)] hover:underline transition-colors text-[10px] font-medium mx-px"
      >
        [{citationLabel(index, memoryRef)}]
      </button>
    </sup>
  );
}

