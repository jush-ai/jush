/** The charts and small pages in a conversation's replies. */
import { PROCESS_ORIGIN, segment, type CoreRoutes } from './routes'

export interface ConversationWidgets {
  /**
   * The page of the widget `id`, such as `w1`, as a reply names it: an HTML
   * document that loads nothing from Jush, which the program's server
   * answers as it is, its headers included. They sandbox it, so its scripts
   * reach nothing of the program's. For a widget that is not the
   * conversation's, a page with the status 404, which says so in its place.
   */
  document(id: string): Promise<Response>
}

export function conversationWidgets(routes: CoreRoutes, conversation: string): ConversationWidgets {
  return {
    document: (id) => routes.process.fetch(new Request(
      PROCESS_ORIGIN + routes.path(`/conversations/${segment(conversation)}/plugins/widget/blocks/widget/${segment(id)}`),
    )),
  }
}
