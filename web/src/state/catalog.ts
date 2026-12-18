import { reactive } from 'vue'
import type { AlbumRef, ArtistRef, Track } from '../types'
export type CatalogSelection = { kind: 'artist'; artist: ArtistRef } | { kind: 'album'; album: AlbumRef } | { kind: 'tracks'; title: string; tracks: Track[] } | { kind: 'songlist'; title: string; platform: string; id: string }
export const catalogPanel = reactive({ show: false, selection: null as CatalogSelection | null })
export function openArtist(artist: ArtistRef): void { catalogPanel.selection = { kind: 'artist', artist }; catalogPanel.show = true }
export function openAlbum(album: AlbumRef): void { catalogPanel.selection = { kind: 'album', album }; catalogPanel.show = true }
export function openTracks(title: string, tracks: Track[]): void { catalogPanel.selection = { kind: 'tracks', title, tracks }; catalogPanel.show = true }
export function openSonglist(platform: string, id: string, title: string): void { catalogPanel.selection = { kind: 'songlist', platform, id, title }; catalogPanel.show = true }
