import type { Lyrics } from '../types'
export interface LrcLine { at: number; text: string; translation?: string; romanization?: string }
export function parseLrc(raw: string | null | undefined): LrcLine[] {
  if (!raw) return []
  const offset = Number(raw.match(/\[offset:([+-]?\d+)\]/i)?.[1] ?? 0)
  const lines: LrcLine[] = []
  for (const line of raw.split(/\r?\n/)) {
    const tags = [...line.matchAll(/\[(?:(\d+):)?(\d{1,3}):(\d{1,2})(?:[.:](\d{1,3}))?\]/g)]
    const text = line.replace(/\[[^\]]*\]/g, '').trim()
    if (!text) continue
    for (const tag of tags) {
      const seconds = Number(tag[3]); if (seconds >= 60) continue
      const fraction = tag[4] ? Number(tag[4].padEnd(3, '0')) : 0
      lines.push({ at: Math.max(0, Number(tag[1] ?? 0) * 3600000 + Number(tag[2]) * 60000 + seconds * 1000 + fraction + offset), text })
    }
  }
  return lines.sort((a, b) => a.at - b.at)
}
export function combineLyrics(lyrics: Lyrics): LrcLine[] {
  const original = parseLrc(lyrics.lyric)
  const translated = parseLrc(lyrics.tlyric)
  const romanized = parseLrc(lyrics.rlyric)
  let translationIndex = 0; let romanizationIndex = 0
  return original.map(line => {
    // 保留 find 的语义：取窗口内最早的一行，同一行可供相邻原文复用。
    while (translationIndex < translated.length && translated[translationIndex]!.at < line.at - 500) translationIndex++
    while (romanizationIndex < romanized.length && romanized[romanizationIndex]!.at < line.at - 500) romanizationIndex++
    const translation = translated[translationIndex]; const romanization = romanized[romanizationIndex]
    return { ...line, translation: translation && translation.at <= line.at + 500 ? translation.text : undefined, romanization: romanization && romanization.at <= line.at + 500 ? romanization.text : undefined }
  })
}
export function activeLyric(lines: LrcLine[], positionMs: number): number {
  let low = 0; let high = lines.length
  while (low < high) { const middle = Math.floor((low + high) / 2); if (lines[middle]!.at <= positionMs) low = middle + 1; else high = middle }
  return low - 1
}
