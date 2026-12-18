import { reactive } from 'vue'
import { allPages, api } from '../api'
import type { Rating, StarItem, Track } from '../types'
import { onSessionReset } from './auth'

export const libraryMeta = reactive({ stars: new Set<string>(), ratings: new Map<string, number>(), loaded: false })
let pending: Promise<void> | null = null
let generation = 0
let controller = new AbortController()
onSessionReset(() => { generation++; controller.abort(); controller = new AbortController(); libraryMeta.stars.clear(); libraryMeta.ratings.clear(); libraryMeta.loaded = false; pending = null })
export async function loadLibraryMeta(force = false): Promise<void> {
  if (libraryMeta.loaded && !force) return
  if (pending) return pending
  const current = generation
  pending = Promise.all([allPages<StarItem>('/library/stars?kind=track', controller.signal), allPages<Rating>('/library/ratings', controller.signal)]).then(([stars, ratings]) => {
    if (current !== generation) return
    libraryMeta.stars = new Set(stars.flatMap(star => star.kind === 'track' ? [star.trackId] : []))
    libraryMeta.ratings = new Map(ratings.map(rating => [rating.trackId, rating.rating])); libraryMeta.loaded = true
  }).finally(() => { if (current === generation) pending = null })
  return pending
}
export async function toggleTrackStar(track: Track): Promise<void> {
  const token = generation
  const signal = controller.signal
  await loadLibraryMeta()
  if (token !== generation || signal.aborted) return
  const starred = !libraryMeta.stars.has(track.id)
  await api('/library/stars', { method: 'POST', body: { starred, items: [{ kind: 'track', trackId: track.id }] }, signal })
  if (token !== generation || signal.aborted) return
  if (starred) libraryMeta.stars.add(track.id); else libraryMeta.stars.delete(track.id)
}
export async function rateTrack(track: Track, rating: number): Promise<void> {
  const token = generation
  const signal = controller.signal
  await api('/library/ratings', { method: 'PUT', body: { trackId: track.id, rating }, signal })
  if (token !== generation || signal.aborted) return
  if (rating) libraryMeta.ratings.set(track.id, rating); else libraryMeta.ratings.delete(track.id)
}
