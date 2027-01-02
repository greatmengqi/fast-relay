export function fuzzyScore(query: string, candidate: string): number | null {
  const needle = query.trim().toLowerCase();
  if (needle.length === 0) {
    return 0;
  }
  const haystack = candidate.toLowerCase();
  let score = 0;
  let hayIndex = 0;
  let lastMatch = -1;
  for (const ch of needle) {
    const found = haystack.indexOf(ch, hayIndex);
    if (found < 0) {
      return null;
    }
    if (found === lastMatch + 1) {
      score += 8;
    }
    if (found === 0 || /[\s/[\]_.:-]/.test(haystack[found - 1] ?? " ")) {
      score += 5;
    }
    score -= Math.min(found - hayIndex, 12) * 0.1;
    lastMatch = found;
    hayIndex = found + 1;
  }
  score += Math.max(0, 24 - needle.length) * 0.05;
  const minScore = needle.length <= 1 ? 0 : (needle.length - 1) * 4;
  return score >= minScore ? score : null;
}

export function matchesFilter(haystack: string, query: string): boolean {
  const trimmed = query.trim().toLowerCase();
  if (trimmed.length === 0) {
    return true;
  }
  const lower = haystack.toLowerCase();
  return trimmed.split(/\s+/).every((token) => lower.includes(token));
}
