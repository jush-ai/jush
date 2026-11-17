import type { CredentialRequestView } from '@jush-agent/web-ui/requests/types'

/** The design's example: an API key to add Google as a provider, one hidden field, kept for an hour. */
export function googleKeyRequest(): CredentialRequestView {
  return {
    id: 'cr-google',
    name: 'Google API key',
    reason: 'To add Google as a provider',
    fields: [{ name: 'key', label: 'API key', kind: 'secret' }],
    keep: '1h',
    renewal: false,
  }
}

/** A sign-in: a visible user name and a hidden password, kept for 30 days. */
export function signInRequest(): CredentialRequestView {
  return {
    id: 'cr-linear',
    name: 'Linear sign-in for alex',
    reason: 'To file the issues you listed in the Linear project',
    fields: [
      { name: 'user', label: 'User name', kind: 'visible' },
      { name: 'password', label: 'Password', kind: 'secret' },
    ],
    keep: '30d',
    renewal: false,
  }
}

/** A deploy token the user asked the agent to keep using: kept until the user removes it. */
export function deployTokenRequest(): CredentialRequestView {
  return {
    id: 'cr-deploy',
    name: 'GitHub token for deploys',
    reason: 'To deploy the site whenever you ask',
    fields: [{ name: 'token', label: 'Personal access token', kind: 'secret' }],
    keep: 'always',
    renewal: false,
  }
}

/** A credential kept an hour that ran out: the agent asks for its fields again. */
export function renewalRequest(): CredentialRequestView {
  return { ...googleKeyRequest(), id: 'cr-renewal', reason: 'The saved key was rejected; it may have been rotated', renewal: true }
}

/** What the backend says of values that do not match the request's fields. */
export const INVALID_ANSWER = 'The value of “API key” can be at most 64 KiB.'

/** What the backend says of an answer that would renew a saved credential with other fields. */
export const FIELDS_DIFFER =
  '“Google API key” already has other fields; answer with the same fields or choose another name.'
