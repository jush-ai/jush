/**
 * An agent's credential requests as the page shows them, and the user's answer
 * to one. The host maps its data to these.
 */

/** How a credential's field is meant to be used: a secret is typed hidden, a visible one is shown as it is. */
export type CredentialFieldKind = 'secret' | 'visible'

/** A field of a credential: the name an agent reads it by, the label the user sees, and its kind. */
export interface CredentialFieldView {
  name: string
  label: string
  kind: CredentialFieldKind
}

/** How long a credential is kept: a time from its save, or until the user removes it. */
export type CredentialKeep = '1h' | '1d' | '30d' | 'always'

/** A credential an agent asks the user to save: new, or new values of the saved one of that name. */
export interface CredentialRequestView {
  id: string
  name: string
  /** Why the agent asks; empty when it gave none. */
  reason: string
  fields: CredentialFieldView[]
  /** How long the credential is kept once saved, as the agent decided; the card says it. */
  keep: CredentialKeep
  /** A credential of this name is saved already: the card asks for its fields again. */
  renewal: boolean
}

/**
 * The user's answer to a credential request: each field's value by its name,
 * kept as the request's `keep` says, or a decline.
 */
export type CredentialRequestAnswer =
  | { answer: 'save'; values: Record<string, string> }
  | { answer: 'decline' }
