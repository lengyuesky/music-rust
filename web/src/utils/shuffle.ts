// 每个键对应一个队列位置，重复曲目 ID 也拥有不同的键。
export interface ShuffleOrder { history: number[]; cursor: number; remaining: number[]; nextRound: number[] | null }
type Random = () => number
function shuffled(keys: number[], random: Random): number[] {
  const result = [...keys]
  for (let index = result.length - 1; index > 0; index--) {
    const target = Math.floor(random() * (index + 1))
    ;[result[index], result[target]] = [result[target]!, result[index]!]
  }
  return result
}
export function createShuffleOrder(keys: number[], current: number | undefined, random: Random = Math.random): ShuffleOrder {
  const history = current !== undefined && keys.includes(current) ? [current] : []
  return { history, cursor: history.length - 1, remaining: shuffled(keys.filter(key => key !== history[0]), random), nextRound: null }
}
export function prepareShuffleNext(order: ShuffleOrder, keys: number[], random: Random = Math.random, avoid: number[] = []): ShuffleOrder {
  if (order.history[order.cursor + 1] !== undefined || order.remaining.length || order.nextRound || !keys.length) return order
  const nextRound = shuffled(keys, random)
  const last = order.history[order.cursor]
  // 尽量避免连续播放同一曲目；全是重复 ID 时至少避免同一个队列位置。
  const excluded = avoid.length ? avoid : [last]
  if (excluded.includes(nextRound[0]!)) {
    let target = nextRound.findIndex(key => !excluded.includes(key))
    if (target < 0) target = nextRound.findIndex(key => key !== last)
    if (target > 0) [nextRound[0], nextRound[target]] = [nextRound[target]!, nextRound[0]!]
  }
  return { ...order, nextRound }
}
export function nextShuffleKey(order: ShuffleOrder): number | undefined { return order.history[order.cursor + 1] ?? order.remaining[0] ?? order.nextRound?.[0] }
export function stepShuffle(order: ShuffleOrder, direction: number): ShuffleOrder {
  // 本轮开头的“上一首”不切歌，也不重新抽取随机曲目。
  if (direction < 0) return order.cursor > 0 ? { ...order, cursor: order.cursor - 1 } : order
  if (order.history[order.cursor + 1] !== undefined) return { ...order, cursor: order.cursor + 1, remaining: order.remaining.filter(key => key !== order.history[order.cursor + 1]) }
  if (order.remaining.length) return { ...order, history: [...order.history, order.remaining[0]!], cursor: order.history.length, remaining: order.remaining.slice(1) }
  if (order.nextRound?.length) return { history: [order.nextRound[0]!], cursor: 0, remaining: order.nextRound.slice(1), nextRound: null }
  return order
}
export function selectShuffleKey(order: ShuffleOrder, key: number): ShuffleOrder {
  if (order.history[order.cursor] === key) return order
  // 点选保留实际历史及其他未播位置；返回历史后点选则丢弃前进历史。
  const history = [...order.history.slice(0, order.cursor + 1), key]
  return { history, cursor: history.length - 1, remaining: order.remaining.filter(value => value !== key), nextRound: null }
}
export function insertShuffleKey(order: ShuffleOrder, key: number, next: boolean, random: Random = Math.random): ShuffleOrder {
  if (next) {
    // 显式“下一首”优先于之后的普通追加，未开始播放前仍保留在未播集合中。
    const history = [...order.history]; history.splice(order.cursor + 1, 0, key)
    return { ...order, history, remaining: [key, ...order.remaining], nextRound: null }
  }
  const remaining = [...order.remaining]
  remaining.splice(Math.floor(random() * (remaining.length + 1)), 0, key)
  return { ...order, remaining, nextRound: null }
}
export function removeShuffleKey(order: ShuffleOrder, key: number): ShuffleOrder {
  const cursor = order.history.slice(0, order.cursor + 1).filter(value => value !== key).length - 1
  return { history: order.history.filter(value => value !== key), cursor, remaining: order.remaining.filter(value => value !== key), nextRound: null }
}
