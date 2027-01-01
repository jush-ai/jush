/** A version of a publication, as its history shows it. */
export interface PublishedVersion {
  number: number
  publishedAt: string
  /** The version whose files it brought back; null for any other. */
  restores: number | null
  files: number
  /** Its files' bytes together. */
  size: number
}

/** Files an agent published at an address that stays, as Settings › Published shows them. */
export interface SettingsPublication {
  id: string
  name: string
  url: string
  /** The version in use. */
  current: PublishedVersion
}
