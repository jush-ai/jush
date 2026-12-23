/** The ports a core's devices forward to each other. */
import type { PortForward } from '@jush-agent/protocol'
import type { CoreRoutes } from './routes'

export interface CorePortForwards {
  /**
   * Makes `forwards` the forwards that run, in place of those that ran; the
   * core keeps them until it closes. What each does now is in
   * `core.state.portForwards`, by its id.
   */
  set(forwards: PortForward[]): Promise<void>
}

export function portForwards(routes: CoreRoutes): CorePortForwards {
  return {
    set: (forwards) => routes.send('PUT', '/port-forwards', { forwards }),
  }
}
