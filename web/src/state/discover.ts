import { reactive, toRefs } from 'vue'
import { onSessionReset } from './auth'
import type { AlbumRef, ArtistRef, Board, Songlist, SonglistTagsResponse, Track } from '../types'

const initial = () => ({
  tab: 'search', query: '', searchType: 'tracks' as 'tracks' | 'artists' | 'albums',
  searchResults: { tracks: [] as Track[], artists: [] as ArtistRef[], albums: [] as AlbumRef[], platforms: [] as string[] },
  selectedBoardPlatform: null as string | null, boards: [] as Board[], selectedBoardId: null as string | null, boardTracks: [] as Track[],
  playlistPlatform: null as string | null, playlists: [] as Songlist[], playlistPage: 1, playlistTotal: null as number | null, playlistMore: false,
  songlistTagsByPlatform: {} as Record<string, SonglistTagsResponse>, playlistSortId: '', playlistTagId: '', playlistTagName: '', playlistCategoriesExpanded: false,
})
export const discoverState = reactive(initial())
export function resetDiscoverState(): void { Object.assign(discoverState, initial()) }
export const discoverRefs = toRefs(discoverState)
onSessionReset(resetDiscoverState)
