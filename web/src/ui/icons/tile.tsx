export interface BuiltinBrandMatch {
  file: string;
  mono: boolean;
  brand: string;
}

const MONOGRAM_TINTS: Array<{ bg: string; fg: string }> = [
  { bg: '#18181B', fg: '#F4F3EF' },
  { bg: '#27272A', fg: '#F4F3EF' },
  { bg: '#323230', fg: '#F4F3EF' },
  { bg: '#3F3F46', fg: '#F4F3EF' },
  { bg: '#454440', fg: '#F4F3EF' },
  { bg: '#52525B', fg: '#F4F3EF' },
  { bg: '#232326', fg: '#F4F3EF' },
  { bg: '#2E2D2A', fg: '#F4F3EF' },
];

function hashLabel(str: string): number {
  let h = 0;
  for (let i = 0; i < str.length; i++) {
    h = (h * 31 + str.charCodeAt(i)) >>> 0;
  }
  return h;
}

function getMonogramText(label: string): string {
  const cleaned = (label || '').trim();
  if (!cleaned) return '?';
  const first = cleaned[0];
  if (/[\u3400-\u9fff]/.test(first)) return first;
  const alnum = cleaned.replace(/[^A-Za-z0-9]/g, '');
  if (!alnum) return first.toUpperCase();
  return alnum.slice(0, 2).toUpperCase();
}

export function MonogramTile({
  label,
  seed,
  size,
}: {
  label: string;
  seed: string;
  size: number;
}) {
  const text = getMonogramText(label);
  const tint = MONOGRAM_TINTS[hashLabel(seed || label) % MONOGRAM_TINTS.length];
  const fontSize = Math.round(size * (text.length > 1 ? 0.39 : 0.45));
  return (
    <span
      class="brand-icon-tile brand-tile-monogram"
      style={{
        width: `${size}px`,
        height: `${size}px`,
        background: tint.bg,
        color: tint.fg,
        fontSize: `${fontSize}px`,
      }}
      aria-hidden="true"
    >
      {text}
    </span>
  );
}

export function GroupRouteTile({ size }: { size: number }) {
  return (
    <span
      class="brand-icon-tile brand-tile-group"
      style={{ width: `${size}px`, height: `${size}px` }}
      aria-hidden="true"
    >
      <svg
        width={Math.round(size * 0.56)}
        height={Math.round(size * 0.56)}
        viewBox="0 0 24 24"
        fill="none"
        aria-hidden="true"
      >
        <path
          d="M13 2.5L5.2 13.2h5.4L9.6 21.5 17.8 10.8h-5.4L13 2.5z"
          fill="currentColor"
        />
      </svg>
    </span>
  );
}

export function BrandSvgTile({ match, size }: { match: BuiltinBrandMatch; size: number }) {
  return (
    <span
      class={
        match.mono
          ? 'brand-icon-tile brand-tile-mono'
          : 'brand-icon-tile brand-tile-color'
      }
      style={{ width: `${size}px`, height: `${size}px` }}
      aria-hidden="true"
    >
      <img
        src={`/icons/${match.file}.svg`}
        alt=""
        class={match.mono ? 'brand-svg-mono' : 'brand-svg-color'}
        draggable={false}
      />
    </span>
  );
}

export function WebIconTile({
  dataUrl,
  label,
  size,
}: {
  dataUrl: string;
  label: string;
  size: number;
}) {
  return (
    <span
      class="brand-icon-tile brand-tile-web"
      style={{ width: `${size}px`, height: `${size}px` }}
    >
      <img
        src={dataUrl}
        alt={label}
        class="brand-web-img"
        draggable={false}
      />
    </span>
  );
}
