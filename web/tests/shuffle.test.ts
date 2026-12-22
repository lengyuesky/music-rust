import { describe, expect, it } from 'vitest'
import { createShuffleOrder, insertShuffleKey, nextShuffleKey, prepareShuffleNext, removeShuffleKey, selectShuffleKey, stepShuffle, type ShuffleOrder } from '../src/utils/shuffle'

const random = () => 0
function next(order: ShuffleOrder, keys = [1, 2, 3]): ShuffleOrder { return stepShuffle(prepareShuffleNext(order, keys, random), 1) }
function current(order: ShuffleOrder): number | undefined { return order.history[order.cursor] }

describe('与音频无关的随机播放顺序', () => {
  it('以当前位置开始，一轮不重复，新一轮首项避开刚播完的位置', () => {
    let order = createShuffleOrder([1, 2, 3], 2, random)
    const played = [current(order)]
    for (let index = 0; index < 2; index++) { order = next(order); played.push(current(order)) }
    expect(played[0]).toBe(2); expect(new Set(played).size).toBe(3)
    const last = current(order); order = next(order)
    expect(current(order)).not.toBe(last); expect(order.history).toHaveLength(1)
    const round = [current(order)]
    for (let index = 0; index < 2; index++) { order = next(order); round.push(current(order)) }
    expect(new Set(round).size).toBe(3)
  })
  it('上一首沿实际历史返回，本轮开头保持不动，下一首可沿历史前进', () => {
    const start = createShuffleOrder([1, 2, 3], 1, random)
    expect(stepShuffle(start, -1)).toBe(start)
    const second = next(start); const third = next(second)
    const back = stepShuffle(third, -1)
    expect(current(back)).toBe(current(second)); expect(current(next(back))).toBe(current(third))
  })
  it('预先生成的跨轮目标重复查看不重洗，正式下一首与预览一致', () => {
    let order = createShuffleOrder([1, 2, 3], 1, random)
    order = next(next(order)); const prepared = prepareShuffleNext(order, [1, 2, 3], random)
    expect(prepareShuffleNext(prepared, [1, 2, 3], () => 0.9)).toBe(prepared)
    expect(current(stepShuffle(prepared, 1))).toBe(nextShuffleKey(prepared))
  })
  it('跨轮优先避开同曲目的多个位置，全为重复曲目仍避开同一位置', () => {
    const order: ShuffleOrder = { history: [1], cursor: 0, remaining: [], nextRound: null }
    expect(nextShuffleKey(prepareShuffleNext(order, [1, 2, 3], random, [1, 2]))).toBe(3)
    expect(nextShuffleKey(prepareShuffleNext(order, [1, 2], random, [1, 2]))).toBe(2)
  })
  it('追加进入未播部分，下一首插入优先，点选不漏掉其他未播位置', () => {
    let order = createShuffleOrder([1, 2, 3], 1, random)
    order = insertShuffleKey(order, 4, false, random); order = insertShuffleKey(order, 5, true, random)
    expect(nextShuffleKey(order)).toBe(5)
    order = selectShuffleKey(order, 3)
    expect(current(stepShuffle(order, -1))).toBe(1)
    const played = [3]
    for (let index = 0; index < 3; index++) { order = next(order, [1, 2, 3, 4, 5]); played.push(current(order)!) }
    expect(played).toEqual([3, 5, 4, 2])
  })
  it('从历史返回后插入下一首优先于前进历史，未播放的插入项不会因点选丢失', () => {
    let order = next(next(createShuffleOrder([1, 2, 3], 1, random)))
    order = stepShuffle(order, -1); order = insertShuffleKey(order, 4, true, random)
    expect(current(next(order, [1, 2, 3, 4]))).toBe(4)
    const selected = selectShuffleKey(order, 1)
    expect(selected.remaining).toContain(4)
  })
  it('删除当前、历史及未来位置后游标有效，不会再选已删位置', () => {
    let order = next(createShuffleOrder([1, 2, 3], 1, random))
    const removed = current(order)!
    order = removeShuffleKey(order, removed); order = removeShuffleKey(order, 1)
    const keys = [1, 2, 3].filter(key => key !== removed && key !== 1)
    order = next(order, keys)
    expect(current(order)).toBe(keys[0]); expect(order.cursor).toBe(0)
    expect(order.history).not.toContain(removed); expect(order.remaining).not.toContain(removed)
  })
  it('空队列不前进，单项队列可以进入下一轮且原状态不被修改', () => {
    const empty = createShuffleOrder([], undefined, random)
    expect(next(empty, [])).toBe(empty)
    const order = createShuffleOrder([1], 1, random)
    const snapshot = structuredClone(order); expect(current(next(order, [1]))).toBe(1); expect(order).toEqual(snapshot)
  })
})
