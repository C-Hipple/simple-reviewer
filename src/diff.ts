/** Lines of one file that GitHub accepts review comments on (they appear in the diff). */
export interface FileLines {
  /** Old-file line numbers (removed and context lines): comment with side LEFT. */
  left: Set<number>;
  /** New-file line numbers (added and context lines): comment with side RIGHT. */
  right: Set<number>;
}

export type DiffIndex = Map<string, FileLines>;

type DiffEvent =
  | { kind: 'file'; path: string; oldPath: string | null; newPath: string | null }
  | { kind: 'hunk'; header: string }
  | { kind: 'line'; tag: ' ' | '+' | '-'; oldLine: number | null; newLine: number | null; text: string }
  | { kind: 'other'; text: string };

const HUNK_HEADER = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/;

/** Decode a git C-style quoted path such as "caf\303\251.txt". */
function unquote(quoted: string): string {
  const escapes: Record<string, number> = { n: 10, t: 9, r: 13, a: 7, b: 8, f: 12, v: 11, '"': 34, '\\': 92 };
  const bytes: number[] = [];
  for (let i = 1; i < quoted.length - 1; i++) {
    const ch = quoted[i] ?? '';
    if (ch !== '\\') {
      bytes.push(...Buffer.from(ch));
      continue;
    }
    const next = quoted[++i] ?? '';
    if (/[0-7]/.test(next)) {
      bytes.push(Number.parseInt(quoted.slice(i, i + 3), 8));
      i += 2;
    } else {
      bytes.push(escapes[next] ?? next.charCodeAt(0));
    }
  }
  return Buffer.from(bytes).toString('utf8');
}

/** Path from a `--- a/x` / `+++ b/x` header, or null for /dev/null. */
function headerPath(rest: string): string | null {
  let path = rest.replace(/\t.*$/, '');
  if (path.startsWith('"') && path.endsWith('"')) path = unquote(path);
  if (path === '/dev/null') return null;
  return path.replace(/^[ab]\//, '');
}

function* walkDiff(diff: string): Generator<DiffEvent> {
  let oldPath: string | null = null;
  let inFile = false;
  let oldLine = 0;
  let newLine = 0;
  let oldLeft = 0;
  let newLeft = 0;

  for (const line of diff.split('\n')) {
    if (oldLeft > 0 || newLeft > 0) {
      // Inside a hunk: count lines so content like "--- foo" isn't mistaken for a header.
      const tag = line === '' ? ' ' : line[0];
      if (tag === ' ') {
        yield { kind: 'line', tag, oldLine: oldLine++, newLine: newLine++, text: line.slice(1) };
        oldLeft--;
        newLeft--;
        continue;
      }
      if (tag === '-') {
        yield { kind: 'line', tag, oldLine: oldLine++, newLine: null, text: line.slice(1) };
        oldLeft--;
        continue;
      }
      if (tag === '+') {
        yield { kind: 'line', tag, oldLine: null, newLine: newLine++, text: line.slice(1) };
        newLeft--;
        continue;
      }
      if (tag === '\\') {
        yield { kind: 'other', text: line };
        continue;
      }
      // Malformed hunk; fall back to header parsing.
      oldLeft = 0;
      newLeft = 0;
    }

    if (line.startsWith('diff --git ')) {
      inFile = false;
      oldPath = null;
      yield { kind: 'other', text: line };
    } else if (line.startsWith('--- ')) {
      oldPath = headerPath(line.slice(4));
    } else if (line.startsWith('+++ ')) {
      const newPath = headerPath(line.slice(4));
      const path = newPath ?? oldPath;
      if (path !== null) {
        inFile = true;
        yield { kind: 'file', path, oldPath, newPath };
      }
    } else if (inFile && HUNK_HEADER.test(line)) {
      const match = HUNK_HEADER.exec(line)!;
      oldLine = Number(match[1]);
      oldLeft = match[2] === undefined ? 1 : Number(match[2]);
      newLine = Number(match[3]);
      newLeft = match[4] === undefined ? 1 : Number(match[4]);
      yield { kind: 'hunk', header: line };
    } else {
      yield { kind: 'other', text: line };
    }
  }
}

/** Index of every line a review comment can be attached to, keyed by new path. */
export function indexDiff(diff: string): DiffIndex {
  const index: DiffIndex = new Map();
  let current: FileLines | undefined;
  for (const event of walkDiff(diff)) {
    if (event.kind === 'file') {
      current = index.get(event.path) ?? { left: new Set(), right: new Set() };
      index.set(event.path, current);
    } else if (event.kind === 'line' && current) {
      if (event.oldLine !== null) current.left.add(event.oldLine);
      if (event.newLine !== null) current.right.add(event.newLine);
    }
  }
  return index;
}

/**
 * Rewrite a unified diff with explicit old/new line numbers on every line, so the model
 * can cite exact lines for inline comments instead of counting from hunk headers.
 */
export function annotateDiff(diff: string): string {
  const out: string[] = [];
  const pad = (n: number | null) => (n === null ? '' : String(n)).padStart(6);
  for (const event of walkDiff(diff)) {
    switch (event.kind) {
      case 'file': {
        const label =
          event.oldPath === null
            ? `${event.path} (new file)`
            : event.newPath === null
              ? `${event.path} (deleted)`
              : event.oldPath !== event.newPath
                ? `${event.path} (renamed from ${event.oldPath})`
                : event.path;
        out.push('', `=== FILE: ${label}`, '   OLD    NEW |');
        break;
      }
      case 'hunk':
        out.push(event.header);
        break;
      case 'line':
        out.push(`${pad(event.oldLine)} ${pad(event.newLine)} |${event.tag}${event.text}`);
        break;
      case 'other':
        // Keep binary/rename notices; drop git's own "diff --git"/index/mode noise.
        if (/^(Binary files |rename (from|to) |\(no textual diff)/.test(event.text)) {
          out.push(event.text);
        }
        break;
    }
  }
  return out.join('\n').trim();
}
