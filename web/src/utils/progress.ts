const offset = 8 * 3600000
const dayMs = 86400000
export function beijingDay(at: number): string { return new Date(at + offset).toISOString().slice(0, 10) }
// 累计实际播放的墙钟区间，按固定 UTC+8 分日；拖动音频进度不会凭空增加收听时长。
export function addListeningInterval(days: Record<string, number>, from: number, to: number): void {
  let start = Math.floor(from); const end = Math.floor(to)
  if (!Number.isFinite(start) || !Number.isFinite(end) || end <= start) return
  while (start < end) {
    const nextMidnight = (Math.floor((start + offset) / dayMs) + 1) * dayMs - offset
    const stop = Math.min(end, nextMidnight)
    const day = beijingDay(start); days[day] = (days[day] ?? 0) + stop - start; start = stop
  }
}
