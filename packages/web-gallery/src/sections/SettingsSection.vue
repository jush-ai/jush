<script setup lang="ts">
import { computed, reactive, ref } from 'vue'
import { appOverlayStore } from '@jush-ai/web-ui/overlay/appOverlay'
import SettingsDialog from '@jush-ai/web-ui/settings/SettingsDialog.vue'
import SettingsAccount from '@jush-ai/web-ui/settings/SettingsAccount.vue'
import Button from '@jush-ai/web-ui/ui/Button.vue'
import type { SettingsTab } from '@jush-ai/web-ui/settings/types'
import GalleryOverlayWell from '../components/GalleryOverlayWell.vue'
import GallerySection from '../components/GallerySection.vue'
import GalleryAbout from '../components/GalleryAbout.vue'
import GalleryUpdates, { type UpdatesMoment } from '../components/GalleryUpdates.vue'
import GalleryCloud, { type CloudMoment } from '../components/GalleryCloud.vue'
import GalleryProxies, { type ProxiesMoment } from '../components/GalleryProxies.vue'
import type { NoticesAnswer } from '../fixtures/acknowledgements'
import GallerySettingsFull from '../components/GallerySettingsFull.vue'
import GallerySettingsRows from '../components/GallerySettingsRows.vue'
import GallerySkillsShowcase from '../components/GallerySkillsShowcase.vue'
import GallerySkillsCalls from '../components/GallerySkillsCalls.vue'
import GallerySimulatorsSettings from '../components/GallerySimulatorsSettings.vue'
import GalleryWebSearchCalls from '../components/GalleryWebSearchCalls.vue'
import GalleryWebSearchShowcase from '../components/GalleryWebSearchShowcase.vue'
import GallerySpecimen from '../components/GallerySpecimen.vue'
import {
  settingsSections as productSections,
  withCloudSection,
  withProxiesSection,
  withUpdatesSection,
  withUsersSection,
} from '@jush-ai/web-ui/settings/sections'
import GallerySettingsProviders from '../components/GallerySettingsProviders.vue'
import { createSettingsState, gallerySessions, incompleteProviders, mockProviders } from '../fixtures/settings'
import { galleryPageHost, openExaSignIn, skillsPlugin, simulatorsPlugin, webPlugin } from '../fixtures/plugins'
import { PLUGIN_PAGES } from '../generated/pages'
import { providePageHost, withPluginSections } from '@jush-ai/web-ui/plugins/page'
import { useGalleryView } from '../gallery-views'
import GalleryCredentials from '../components/GalleryCredentials.vue'
import GalleryUsers from '../components/GalleryUsers.vue'
import { createUsersState } from '../fixtures/users'
import GallerySubagents from '../components/GallerySubagents.vue'
import GalleryAgent from '../components/GalleryAgent.vue'
import GalleryStorage from '../components/GalleryStorage.vue'
import GalleryUsage from '../components/GalleryUsage.vue'
import { createSmallModelState } from '../fixtures/small-model'
import { createCredentialState } from '../fixtures/credentials'
import { createSubagentState } from '../fixtures/subagent-profiles'
import { productWould } from '../product-would'
import { t as webSearchText } from '@jush-ai/plugin-web/locales/text'
import SettingsDevices from '@jush-ai/web-ui/settings/SettingsDevices.vue'
import Segmented from '@jush-ai/web-ui/ui/Segmented.vue'
import type { SettingsSessionHost } from '@jush-ai/web-ui/settings/types'
import { demoInstallCommands, demoDeviceReport } from '../fixtures/device-installation'
import { DEMO_RUNNER_RELEASE, DIRECT_SCENARIOS, galleryDevices, useGalleryDevices, type DirectScenario } from '../fixtures/devices'
import type { CloudState } from '@jush-ai/web-ui/cloud/types'

const { view } = useGalleryView()

/**
 * The Devices specimen's devices, its page open on alex-mbp, whose path the
 * segmented control sets to each reason its page gives.
 */
/**
 * How often a full mock's open section was chosen again on its rail, which
 * mounts the section anew, so a page it opened inside itself gives way to
 * the section's own, as the product's address does.
 */
const fullReselects = ref(0)
const directDevices = useGalleryDevices(() => galleryDevices())
directDevices.shown.value = 'mac'
/**
 * Who reads the Storage specimen: an administrator sees the whole server, the
 * Clouds only where the server runs them.
 */
const STORAGE_VIEWERS = [
  { value: 'administrator', label: 'Administrator' },
  { value: 'noClouds', label: 'No Clouds' },
  { value: 'member', label: 'Member' },
] as const
const storageViewer = ref<(typeof STORAGE_VIEWERS)[number]['value']>('administrator')

const directScenario = computed({
  get: () => directDevices.scenarios.value['mac'] ?? 'connected',
  set: (scenario: DirectScenario) => directDevices.setScenario('mac', scenario),
})
/** The Cloud beside them, whose page says it is always connected via the relay. */
const directCloud: CloudState = {
  state: 'running',
  operationId: null,
  phase: null,
  error: null,
  volumes: { systemBytes: 16 * 1024 ** 3, homeBytes: 16 * 1024 ** 3 },
  newerImage: false,
  moveStatus: null,
  deviceId: 'cloud',
  report: demoDeviceReport('linux', DEMO_RUNNER_RELEASE),
}

const anatomy: [string, string][] = [
  [
    'Shell',
    'One large dialog. The rail sits on the page surface with the account name on top and a filter under it, the page on the dialog surface, so it reads like the app itself. A whole unused page stays on the rail and is disabled with an In development tooltip: Data & privacy. A plugin’s section is on the rail while its plugin is on. On a narrow screen, where the app’s side panes become overlays, the dialog fills the window: square corners, no scrim around it. In the phone layout (below 768 px, however wide the dialog still is) it reads as iOS Settings and never shows the rail beside a page: the rail is a list of the sections with rows a finger can hit, and a section slides over it as a page of its own, with a back button to the list. The Phone page shows it on a real phone frame. The filter finds single settings by their label or what people call them (dark mode finds Theme), lists them under their section, and opens one with its row highlighted; Escape in the filter clears it before it closes the dialog.'
  ],
  [
    'Page',
    'A title, one line under it, then titled groups. A group is a card of rows: label and explanation left, the control right.'
  ],
  [
    'Dialogs',
    'A dialog that opens from a page keeps its title, search and buttons in place; only the list or form between them scrolls.'
  ],
  [
    'Readouts',
    'A value the control produces (a size, a temperature) reads out beside the control, never in the explanation under the label.'
  ],
  [
    'Writes',
    'Theme, tone, accent and text size apply as they change. There is no saving indicator. Change email, change password, provider login and Cloud reset are explicit operations with their own phases, not a settings save.'
  ],
  [
    'Cloud',
    'Cloud shows its shared-environment description and its storage: each filesystem’s size, System 16 GB · Home 16 GB, which an administrator sets for the account; the row is hidden before the Cloud’s first start. There is no connection or lifecycle status. Reset progress and errors belong to the reset dialog.'
  ],
  [
    'Providers',
    'A bare rail of providers beside the selected one, with no surface of its own. Every supported subscription is always listed. A dot means attention, for every kind of provider alike: none while it works, yellow while it is not set up, red only when it failed or cannot be reached. A vendor entry starts with its vendor’s endpoint, which a gateway’s may replace, and which returns to the vendor’s, named under it as the default, when the field is cleared; it shows a row for each header its vendor documents, such as Anthropic’s Workspace ID, which sends nothing while empty, and lists the vendor’s models, which a manual list can replace; a compatible API sets its protocol, its endpoint, an optional key and the headers every request carries at any time, lists only the models you add and has nothing to refresh. Team gateway’s Headers: Add Header adds a row with the focus in its name, a name with a colon or one another row has stays in its field with the problem under the row, and {conversation} in a value stands for the conversation’s ID. A subscription entry manages accounts. Adding creates the entry at once, selected, on the page every entry has; Add Model adds the model chosen at once and opens it in Edit Model, the dialog every model opens.'
  ],
  [
    'Credentials',
    'Changing the email asks for the new address and the current password, then a code sent to the new address. Changing the password asks for the current one and the new one twice; length and the match are checked in the dialog, the current password by the server.'
  ],
  [
    'Subagents',
    'A switch that turns subagents on or off for the user; Maximum subagents and Maximum depth, each a number or Unlimited, which asks first in a dialog whose default button, Cancel, keeps the number; then the user’s profiles, each with its own switch. A row names the profile’s model, its prompt and whether its children spawn; a profile whose provider entry, model, effort or tier is gone carries Unavailable, with the missing part as its tooltip. The editor chooses the parent’s model or any provider’s with its effort and tier, and the parent’s prompt or text that replaces it.'
  ],
  [
    'Agent credentials',
    'Keys, tokens and passwords the user keeps for their agents, listed by name with each field’s label and a tag for its kind, Kept until and Last used. A secret field shows dots and an eye that reads its value from the backend and shows it to the user; the value goes again when the pointer or the focus leaves the row. New Credential and Edit open the editor: name, note, how long to keep it, and one card per field with its label, kind and value; a saved field’s value left empty keeps it. Delete asks first.'
  ],
  [
    'Skills',
    'A plugin’s section: the rail lists it under Agent, and the sidebar has an entry that opens it, both only while the Skills plugin is on. The skills Jush keeps are the first pack of their place, each with its history. Git sources are packs of SKILL.md files; a source’s state is one status label after its name, and a skill’s labels say why it is off or never offered. The showcase below pins every state at once.'
  ],
  [
    'Search',
    'A plugin’s section, under Agent in the settings dialog only, while the Web plugin is on; the app’s sidebar has no entry for it, as for Providers. It opens with the switches of Web Search, off until the user turns it on, and Web Fetch, on, each taking its command out of the agent’s while off. Below, it holds the user’s Exa account, signed in or not, the API key, typed and checked or saved and shown by its last four characters, and which of them searches use. The specimens below pin each state and run the calls.'
  ],
  [
    'Users',
    'Under Devices & Data, only for the master and admins. One row per account: nickname with You on the user’s own, Disabled on a disabled one and Hasn’t Chosen a Password on one still to choose its own (a new account, or one an administrator reset), then email, role and when it was last active. A row’s ··· menu has only what the user may do to that account: an admin has Reset Password…, Cloud Storage…, Sign-In Code…, Sign Out Everywhere… and Disable Account… on users and nothing on a peer or the master; the master also has Change Role…. On their own row an administrator has Cloud Storage… alone, since the disks are the server’s. Cloud Storage… sets System and Home in whole GB from 1 to 1024 and says the sizes apply the next time the Cloud starts, a larger disk keeping its size; Save waits for a change, and a size out of range turns its field red and says the range. A disabled account has Enable Account, which asks nothing, in place of the last three. Sign-In Code… shows the Hand Off to Another Device dialog’s QR code and Copy Link for the account, after the administrator’s own confirmation. Add User… asks the email and the role; the server makes the first password, which the last step shows with Copy and New Password beside the sign-in code. Reset Password… asks first and ends on the same last step. Add User…, Reset Password… and Sign-In Code… ask the administrator’s own confirmation when the session was not verified in the last five minutes.'
  ],
  [
    'Proxies',
    'After Cloud for the master and after Users for an admin. The proxies subscription accounts on machines of their own connect through, SOCKS5 or a sing-box outbound, in a rail beside the one selected. + adds one at once, incomplete, which accounts are offered once it is complete. Each field saves as it is left; a password or an outbound is never shown again, only that it is stored. Test says the address the internet saw. Remove asks first, and the server refuses a proxy accounts still connect through.'
  ],
  [
    'Data',
    'The rail entry is disabled with an In development tooltip because every control on the page is deferred. The Data & Privacy specimen below shows its page.'
  ],
  [
    'Sign-in',
    'Each subscription signs in the way its vendor does. Claude Code prints a token from its own CLI, so the dialog walks through install, command and paste. Codex and Grok Build confirm a device code in the browser while the dialog waits.'
  ],
]

const account = { id: 'alex', name: 'Alex' }
const full = createSettingsState()
/** Providers where the only API-key entry is complete: Add, then a vendor, adds an incomplete one. */
/** The full list, Ollama selected: its audio shape, None, its only media section. */
const ordering = createSettingsState()
ordering.selectedProviderId = 'ollama'
ordering.providerDetailOpen = true
const adding = createSettingsState()
adding.providers = mockProviders().filter((entry) => ['claude-code', 'anthropic'].includes(entry.id))
adding.selectedProviderId = 'anthropic'
adding.providerDetailOpen = true
/** Providers each lacking a part: a sign-in, a key, a model, a key and a model. */
/** A user of a shared server: their own subscriptions, and the master's API keys, which the page does not list. */
const sharedKeys = createSettingsState()
sharedKeys.providers = mockProviders().filter((entry) => entry.kind === 'subscription')
sharedKeys.selectedProviderId = 'claude-code'
sharedKeys.providerDetailOpen = true
/** Claude Code's accounts, each connecting through a proxy or from the server. */
const connecting = createSettingsState()
connecting.selectedProviderId = 'claude-code'
connecting.providerDetailOpen = true
/** Antigravity Compat, whose CLI keeps the conversations with each account. */
const keeping = createSettingsState()
keeping.selectedProviderId = 'antigravity-compat'
keeping.providerDetailOpen = true
const incomplete = createSettingsState()
incomplete.providers = incompleteProviders()
incomplete.selectedProviderId = 'google'
incomplete.providerDetailOpen = true
/** The Notifications specimen's stand-in browser, and what it answers when asked. */
const browsers = [
  { value: 'granted', label: 'Browser Allows' },
  { value: 'denied', label: 'Browser Blocks' },
  { value: 'iphone', label: 'Safari on iPhone' },
] as const
type StandInBrowser = (typeof browsers)[number]['value']
const browser = ref<StandInBrowser>('granted')
/** Another browser is one whose site settings were reset: it asks again. */
function useBrowser(next: StandInBrowser): void {
  browser.value = next
  full.notifications.iphone = next === 'iphone'
  full.notifications.answer = next === 'denied' ? 'denied' : 'granted'
  full.notifications.permission = 'default'
  full.notifications.enabled = false
}
/** What the About specimen's stand-in server answers for the notices. */
const noticesAnswers = [
  { value: 'notices', label: 'Notices' },
  { value: 'none', label: 'Development Build' },
  { value: 'failure', label: 'Failure' },
] as const
const noticesAnswer = ref<NoticesAnswer>('notices')
/** Where the Updates specimen's stand-in server starts. */
const updateMoments = [
  { value: 'loading', label: 'Loading' },
  { value: 'loadFailed', label: 'Load Failed' },
  { value: 'upToDate', label: 'Up to Date' },
  { value: 'checking', label: 'Checking' },
  { value: 'offered', label: 'Available' },
  { value: 'preparing', label: 'Getting Ready' },
  { value: 'available', label: 'Ready' },
  { value: 'prepareFailed', label: 'Not Got Ready' },
  { value: 'downloading', label: 'Downloading' },
  { value: 'installing', label: 'Installing the Image' },
  { value: 'failed', label: 'Failed' },
  { value: 'checkFailed', label: 'Check Failed' },
] as const
const updateMoment = ref<UpdatesMoment>('available')
const cloudMoments = [
  { value: 'internetOnly', label: 'Internet Only' },
  { value: 'custom', label: 'Custom' },
  { value: 'simple', label: 'Simple Isolation' },
  { value: 'noGvisor', label: 'No gVisor' },
  { value: 'needsDownload', label: 'gVisor To Download' },
  { value: 'downloading', label: 'Downloading gVisor' },
  { value: 'downloadFailed', label: 'Download Failed' },
  { value: 'managerAway', label: 'Manager Away' },
  { value: 'perAccount', label: 'One per Account' },
  { value: 'loading', label: 'Loading' },
  { value: 'loadFailed', label: 'Load Failed' },
] as const
const cloudMoment = ref<CloudMoment>('custom')
/** Where the Proxies specimen's stand-in server starts. */
const proxiesMoments = [
  { value: 'proxies', label: 'Proxies' },
  { value: 'unavailable', label: 'Can’t Connect' },
  { value: 'none', label: 'None Yet' },
] as const
const proxiesMoment = ref<ProxiesMoment>('proxies')
/** The account specimen on a server without mail. */
const noMail = ref({ name: 'Alex' })
/** The specimen's signed-in browsers: Sign Out drops one, as the product's list would. */
const noMailSessions = reactive<SettingsSessionHost>({
  sessions: gallerySessions(),
  signOut: async (id: string) => {
    noMailSessions.sessions = noMailSessions.sessions.filter((session) => session.id !== id)
    productWould('Sign the Browser Out')
  },
})
// The plugins' sections reach the fixture's skills plugin, and show while the
// fixture's Plugins page has their plugin on, as the product's do.
providePageHost(
  galleryPageHost(
    { skills: skillsPlugin(full.skills), web: webPlugin(full.web), mobile: simulatorsPlugin(full.simulators) },
    { openLink: openExaSignIn },
  ),
)
// The full mock's user is the master of a server that offers updates, whose
// rail lists Users, Cloud, Proxies and Updates.
const sections = computed(() =>
  withUpdatesSection(
    withProxiesSection(
      withCloudSection(
        withUsersSection(
          withPluginSections(productSections(), PLUGIN_PAGES, (plugin) =>
            full.plugins.some((entry) => entry.id === plugin && entry.enabled),
          ),
          'master',
        ),
        'master',
      ),
      'master',
    ),
    true,
  ),
)
/** The Users specimens: the master's page, an admin's, and the master's at phone width. */
const usersAsMaster = createUsersState('alex', { mode: 'isolated', subscriptions: false })
// Ana's server runs its Clouds on Simple Isolation, which has no storage limits.
const usersAsAdmin = createUsersState('ana', undefined, false)
const usersNarrow = createUsersState('alex', { mode: 'shared', subscriptions: false })
const fullTab = ref<SettingsTab | null>('models')
const fullNarrowTab = ref<SettingsTab | null>(null)
// Each pinned dialog closes from its own Close and opens again in place from Open,
// as the product's settings dialog does.
const fullOpen = ref(true)
const fullNarrowOpen = ref(true)

// The Subagents section with subagents turned off: the profiles stay, muted.
const subagentsOff = createSubagentState(false)
/** Agent: a chosen model the entry no longer lists, and small requests kept on the conversation's provider. */
const smallModelGone = createSmallModelState({ providerId: 'anthropic', modelId: 'claude-haiku-3', thinkingEffort: null })
const smallModelSameProvider = createSmallModelState(null, true)

/** The Credentials section without a credential. */
const noCredentials = createCredentialState([])


</script>

<template>
  <div class="flex flex-col gap-10">
    <template v-if="view === 'settings'">
      <GallerySection
        title="Settings"
        note="The product settings dialog and each of its panels, pinned open with mocked state."
      >
        <dl
          class="grid max-w-3xl grid-cols-[7rem_minmax(0,1fr)] gap-x-4 gap-y-2 text-[13px] leading-5"
        >
          <template v-for="[term, detail] in anatomy" :key="term">
            <dt class="select-none text-fg-subtle">{{ term }}</dt>
            <dd class="text-fg-muted">{{ detail }}</dd>
          </template>
        </dl>
      </GallerySection>

      <GallerySection
        title="Rows"
        note="Label and explanation on the left, the control on the right. Each row decides by its own content: where the label would be left less than 9rem beside its control, the control drops under it, as in iOS Settings, whatever the language or the card’s width. A text field, a slider, a segmented control or a menu button then fills the row, the segments sharing the width with each label whole and the menu button keeping its value at the start and its chevron at the end, while a switch and a button keep their size at the right edge. A title wraps at its words and is cut only where one word is wider than the line. What needs the row’s whole width, such as an account’s usage bars, takes a line of its own under the name and the controls at every width, the controls then aligned with the name; Refresh reads the usage again."
      >
        <GallerySpecimen variant="Wide" wide>
          <div class="w-full max-w-xl">
            <GallerySettingsRows />
          </div>
        </GallerySpecimen>
        <GallerySpecimen variant="Narrow · 320px">
          <div class="w-[320px] max-w-full">
            <GallerySettingsRows />
          </div>
        </GallerySpecimen>
        <GallerySpecimen variant="Phone · 390px · Japanese">
          <div class="w-[390px] max-w-full" lang="ja">
            <GallerySettingsRows ja />
          </div>
        </GallerySpecimen>
        <GallerySpecimen variant="Narrow · 280px · Japanese">
          <div class="w-[280px] max-w-full" lang="ja">
            <GallerySettingsRows ja />
          </div>
        </GallerySpecimen>
      </GallerySection>

      <GallerySection
        title="Devices · Direct Channel"
        note="A device’s row names it and says its system and its state; the reason waits on the device’s own page, which the row opens and whose back button returns to the list. The page’s header names the device and its state, Connected via This Computer, LAN or P2P by the kind of path the peer stands on, or Connected via relay, its dot the state’s colour, green while online whichever path; its icon is as tall as the name and status lines together. Connection is one group of rows, as macOS’s Wi-Fi settings: Route, Automatic, Prefer P2P or Relay Only, with one line for the chosen one; P2P, while the device is online and not Relay Only, its subtitle why it is not connected, in the design table’s words, or the kind and the address it is connected through, LAN · 192.168.1.20, with Try Again, there without a P2P connection and loading only for the attempt it started, and Details…, which opens Connection Details; and Latency, both paths’ figures from this browser’s last measurement, the peer’s path by its kind, with when they were taken under them, Not measured before the first and Measuring… while it runs, with Measure, which measures again and is loading only for the measurement it started; showing the page measures nothing, only Measure and a change of the path in use do, and the figures stay until the new ones replace them. studio-pc was never measured from this browser; it runs Windows with its account’s limited rights, so Administrator rights reads No, with Request, which is busy while the prompt shows on the device, whoever asked, and the row reads Yes once it was allowed there; front-desk’s Windows account is not an administrator, so its row reads No and says why, with no Request. Rename… renames; Replace… opens the pairing dialog to swap a new runner into the same slot while keeping its name, projects and conversations; Revoke… asks first, and the device leaves the list. build-01 is offline: its header gives the command that starts it, with Copy, and, since lingering is off for its user, says it starts only once alex logs in, with the command that turns lingering on. lab-workstation-with-a-long-hostname runs no systemd: its header says that it won’t start Jush by itself after a restart, and why, whatever its state. gpu-worker is restricted and ephemeral: its row marks it Restricted and Ephemeral, its Device group shows Access (switching Restricted to Full asks for confirmation; Full to Restricted applies at once) and Lifecycle (revoked after 10 min offline). Set alex-mbp’s path to see each state, LAN, This Computer and P2P being the three kinds of P2P path; the Cloud’s page says only that it is connected via relay."
      >
        <div class="flex w-full max-w-2xl flex-col gap-4">
          <Segmented v-model="directScenario" :options="DIRECT_SCENARIOS" size="sm" />
          <div class="@container rounded-xl border border-line bg-surface-dialog p-6">
            <SettingsDevices
              :cloud="directCloud"
              :devices="directDevices.devices.value"
              :shown="directDevices.shown.value"
              :runner-release="DEMO_RUNNER_RELEASE"
              :overlay-store="appOverlayStore"
              :install-commands="demoInstallCommands"
              :claim-device="directDevices.claim"
              @show="directDevices.shown.value = $event"
              @set-route="directDevices.setRoute"
              @set-restricted="directDevices.setRestricted"
              @try-now="directDevices.tryNow"
              @measure="directDevices.measure"
              @revoke="directDevices.revoke"
              @elevate="directDevices.elevate"
              @rename="directDevices.rename"
              @reset-cloud="productWould('Reset the Cloud Environment')"
              @retry="productWould('Load the Devices Again')"
            />
          </div>
        </div>
      </GallerySection>

      <GallerySection
        title="Storage"
        note="The server first: its disk as one bar, Jush’s kinds in color, what other programs take in grey and the free room, with a row for each kind; an administrator sets how long the log is kept and how large it grows, and a member sees only their own conversations and attachments. Then the rules every device cleans up by, for temporary files and for the cache, each an age and a size per device, and the devices, each with what Jush keeps on it. A device’s page has its disk, the three kinds with Clean Up…, Clear… and Delete…, each asking first, and its conversations, largest first, each with Empty…, or Clean Up while it runs. Each button measures again and keeps its spinner until the device answers; build-01 is offline, so its buttons are off; studio-pc never measured."
      >
        <div class="flex w-full max-w-2xl flex-col gap-4">
          <Segmented v-model="storageViewer" :options="STORAGE_VIEWERS" size="sm" />
          <div class="@container rounded-xl border border-line bg-surface-dialog p-6">
            <GalleryStorage :viewer="storageViewer" />
          </div>
        </div>
      </GallerySection>

      <GallerySection
        title="Usage"
        note="What the user’s requests used over a period of the calendar, in the page’s time zone, opening on the current month: ‹ and › step a period back and forth, › no further than the current one, and D, W, M and Y choose a day of hours, a week or a month of days, or a year of months. Three figures, the equivalent API price, the tokens and the requests, then a chart of the period stacked by the five rows of the largest price and one Other, measured in price or in tokens; resting the pointer on a bar, or a tap, shows its stacks. The rows are the accounts, each subscription by its email and a tag, an API key by its provider, a removed account as such; or the models; or, for an administrator of a shared instance, the users. Each row has its requests, its tokens, kind by kind on hover, its price and its share of the largest. Notes under the rows say what the price leaves out: requests to a model without a price, and media priced in another currency. Every change reads the report again a beat later and keeps the last one in place meanwhile; a period before last year has no requests."
      >
        <GallerySpecimen variant="Member" wide>
          <div class="@container w-full max-w-2xl rounded-xl border border-line bg-surface-dialog p-6">
            <GalleryUsage viewer="member" />
          </div>
        </GallerySpecimen>
        <GallerySpecimen variant="Administrator · a bar’s tip" wide>
          <div class="@container w-full max-w-2xl rounded-xl border border-line bg-surface-dialog p-6">
            <GalleryUsage viewer="administrator" :pinned-tip="3" />
          </div>
        </GallerySpecimen>
        <GallerySpecimen variant="Phone · 390px">
          <div class="@container w-[390px] rounded-xl border border-line bg-surface-dialog p-4">
            <GalleryUsage viewer="member" />
          </div>
        </GallerySpecimen>
        <GallerySpecimen variant="First read">
          <div class="@container w-[390px] rounded-xl border border-line bg-surface-dialog p-4">
            <GalleryUsage state="loading" />
          </div>
        </GallerySpecimen>
        <GallerySpecimen variant="Failed read">
          <div class="@container w-[390px] rounded-xl border border-line bg-surface-dialog p-4">
            <GalleryUsage state="failed" />
          </div>
        </GallerySpecimen>
      </GallerySection>

      <GallerySection
        title="Users"
                note="Settings › Users as the master sees it, as an admin sees it, and at a phone’s width: a rail of the accounts, searched by name and email, beside the one selected; on the phone an entry opens in the rail’s place. The master’s rail starts with General Settings, which switches providers between Each User’s Own and Shared after a question that says what users lose and keep, and a toast says what the product would do (the narrow one starts shared). Every row acts on its own specimen: a role chosen asks first, then moves the account; Cloud storage changes the account’s disks (Bo has a 64 GB home); Show Code… and Reset… show a sign-in code and a new password, the first of those in five minutes asking for a password (any but wrong confirms); Sign Out Everywhere… and Disable… toast what the product would do to the account’s sessions, and Enable gives a disabled account back. The rail’s + adds an account (alex@example.com is taken) and ends on its password and QR code; Lena and Joe show the new-account and disabled looks. As the admin, Ana, the master’s account and the other admin’s show their facts alone, and her own offers Cloud storage alone; her server runs its Clouds on Simple Isolation, so Cloud storage is disabled and says why in place of its description."
      >
        <GallerySpecimen variant="Master" wide>
          <div class="@container w-full max-w-2xl rounded-xl border border-line bg-surface-dialog p-6">
            <GalleryUsers :state="usersAsMaster" />
          </div>
        </GallerySpecimen>
        <GallerySpecimen variant="Admin" wide>
          <div class="@container w-full max-w-2xl rounded-xl border border-line bg-surface-dialog p-6">
            <GalleryUsers :state="usersAsAdmin" />
          </div>
        </GallerySpecimen>
        <GallerySpecimen variant="Narrow · 360px">
          <div class="@container w-[360px] max-w-full rounded-xl border border-line bg-surface-dialog p-4">
            <GalleryUsers :state="usersNarrow" />
          </div>
        </GallerySpecimen>
      </GallerySection>

      <GallerySection
        title="Providers · Order and Media"
        note="The list’s order is the one generated media follow, subscriptions before API keys: drag a signed-in subscription or a key within its group, or move the focused row with Option and the Up or Down arrow, and it stays where it lands; a subscription nobody signed in to follows them and does not move. Under its Models, each entry has a section for each kind of media it can make: Codex’s Images has its Image Generation switch and the vendor’s image models, newest first with their release dates, read only; Grok’s switch is off, so its models are grey, and its Videos has Video Generation on with the subscription’s three video models. Ollama, a compatible API, makes no images or videos: its only media section is Audio, whose protocol is None; choose OpenAI Speech and Audio Generation and Add Audio Model appear, and a model added edits only its ID and name; set the protocol to None again and the switch and the models go. OpenAI’s key has Audio below its Videos, with its speech models newest first and their kind. ElevenLabs makes media alone: its page has its key and its Audio, with speech, music and sound effect models, and no Models; its Test Connection reads its vendor’s model list. BytePlus ModelArk makes media alone too, Seedream’s images and Seedance’s videos, and Doubao Speech Seed speech and Seed Audio, each with the catalog’s models, as ByteDance lists none to a key; their Test Connection sends a request ByteDance refuses for its body, which passes the key. A MiniMax entry adds MiniMax’s Images, Hailuo’s Videos and its speech below its Models, while a MiniMax Token Plan adds none."
      >
        <div class="h-[640px] w-full max-w-4xl @container rounded-xl border border-line bg-surface-dialog p-6">
          <GallerySettingsProviders :state="ordering" />
        </div>
      </GallerySection>

      <GallerySection
        title="Providers · Adding"
        note="Add in the API Keys caption offers a compatible API or a vendor, and choosing one creates the entry at once, selected, with the yellow dot and nothing red. Pick Google, paste any key into the API key field, and Add Model finds Gemini on models.dev, adds it and opens it in Edit Model. Or add a compatible API: it is Compatible API, then Compatible API (2), speaking Anthropic Messages with no endpoint; set its protocol, its endpoint and, if you like, a key, and add a model. The dot goes with the last part."
      >
        <div class="h-[640px] w-full max-w-4xl @container rounded-xl border border-line bg-surface-dialog p-6">
          <GallerySettingsProviders :state="adding" />
        </div>
      </GallerySection>

      <GallerySection
        title="Providers · Shared"
        note="Settings › Providers as a user of a server whose providers are shared sees it: the user signs in to, orders and removes their own subscriptions, which nobody else uses, as on any server, and infers with the API keys the master shares, so the API Keys group lists none, has no Add, and says whose keys they are."
      >
        <div class="h-[640px] w-full max-w-4xl @container rounded-xl border border-line bg-surface-dialog p-6">
          <GallerySettingsProviders :state="sharedKeys" shared-api-keys />
        </div>
      </GallerySection>

      <GallerySection
        title="Providers · Connect Through"
        note="Claude Code’s and Antigravity’s CLIs run on the server’s machines, so each of their accounts says what it connects through once the server has a complete proxy (Settings › Proxies): Server, or a proxy by name. alex@example.com goes through Tokyo, alex@family.example from the server on a machine of its own, and alex@work.example from the server on the shared Subscriptions machine. A proxy chosen for an account on a machine of its own applies at once, as does another proxy for one already on a proxy; Server asks first, naming the proxy the account leaves and saying the vendor will see the server’s address. A proxy chosen for an account on the shared machine asks to sign in again, and the sign-in runs through it. Add Account asks first what the new account connects through; Sign In Again keeps what the account had (sam@example.com, from the server)."
      >
        <div class="h-[640px] w-full max-w-4xl @container rounded-xl border border-line bg-surface-dialog p-6">
          <GallerySettingsProviders :state="connecting" />
        </div>
      </GallerySection>

      <GallerySection
        title="Providers · Conversations Kept by the CLI"
        note="Antigravity Compat’s CLI keeps each conversation with the account that started it, so its page has no Rotation for its two accounts and no Share. alex@family.example, on a machine of its own, is signed out: Sign In Again asks first, saying a new machine leaves its conversations behind. alex@example.com is on the shared Subscriptions machine: a proxy chosen for it says the same before it signs in again. Unlike Antigravity’s, its Add Account warns of no terms."
      >
        <div class="h-[640px] w-full max-w-4xl @container rounded-xl border border-line bg-surface-dialog p-6">
          <GallerySettingsProviders :state="keeping" />
        </div>
      </GallerySection>

      <GallerySection
        title="Providers · Incomplete"
        note="An entry that cannot run yet wears the yellow dot and nothing red, since nothing has failed: a compatible API with no model says No models yet in plain text, with Add Model and no refresh, and a subscription nobody signed in to says so. Google, a vendor, has its vendor’s endpoint and lacks its key; Lab Server lacks its first model, Compatible API, just added, its endpoint and a model, with its key optional, Codex its sign-in. The dot goes the moment the last part is saved."
      >
        <div class="h-[640px] w-full max-w-4xl @container rounded-xl border border-line bg-surface-dialog p-6">
          <GallerySettingsProviders :state="incomplete" />
        </div>
      </GallerySection>

      <GallerySection
        title="Notifications"
        note="Notifications come by push, so they reach the user with every Jush page closed. They are off until turned on, and belong to this browser. Turning them on asks the browser; switch the stand-in browser to see each. Blocked, the switch goes back off and the row says where to allow them again; a browser that already blocks the site answers without asking. Safari on iPhone pushes only to Jush on the Home Screen: there turning notifications on shows how to add it, Share, Add to Home Screen, then Jush itself, and the row then says so with How to Add, which shows the steps again. Quiet While I’m on Another Device, on until turned off, keeps this browser from notifying of a turn’s end while the user is using Jush on another device, that is, acted on it in the last 10 minutes; nothing comes later. Permission requests and the agent’s notifications always come. The four switches under it choose what notifies, the agent’s own jush notify send among them, and wait for notifications to be on."
      >
        <div class="flex w-full max-w-2xl flex-col gap-4">
          <Segmented
            :model-value="browser"
            :options="browsers"
            size="sm"
            @update:model-value="useBrowser"
          />
          <div class="rounded-xl border border-line bg-surface-dialog p-6">
            <GallerySettingsFull tab="notifications" :state="full" />
          </div>
        </div>
      </GallerySection>

      <GallerySection
        title="About"
        note="The version, and Acknowledgements, a page of its own with a back button to About: the third-party notices of the release, read when the page opens. Switch what the stand-in server answers: the notices; none, as a development build has; or a failure, whose Retry reads them again."
      >
        <div class="flex w-full max-w-2xl flex-col gap-4">
          <Segmented
            v-model="noticesAnswer"
            :options="noticesAnswers"
            size="sm"
          />
          <div class="@container rounded-xl border border-line bg-surface-dialog p-6">
            <GalleryAbout :answer="noticesAnswer" />
          </div>
        </div>
      </GallerySection>

      <GallerySection
        title="Updates"
        note="For the master and admins of a server that jush-server installed, before About: the release it runs, the newest of its channel with Update Now, Check Now with when it last looked, the channel, Beta or Canary, and Download updates automatically, off at first. A check runs every hour on Canary and every day on Beta; with the switch on, a newer release it finds is got ready in the background, and turning it on gets the one offered ready at once: downloaded, unpacked, its gVisor and Cloud image installed and its runner on the devices, which the second line follows, a bar with its bytes while it downloads, Installing in the background, then Ready to install, or why it could not, tried again at the next check. The release offered says how long ago it was published, and the third line links its notes, or those of the release the server runs, so the row keeps its height in every state. Update Now counts the agents at work, then asks, naming them; then the row lists every step of the update, what was got ready ahead already installed, each with what it did and how long it took or how far it is, under a bar of the whole, and says which step runs. The paired devices download the new runner meanwhile, and no step waits for them: a device not done by the restart updates after it. From the restart every page shows the Updating Jush screen (Overlays). An update that failed keeps its list, the failed step saying why, until the next one. Until the page holds the server's state, as after an update reloads it here, the title shows over Loading…, or over Retry when the read failed. The stand-in server runs 0.1.5469: Beta has nothing newer, Canary offers 0.1.5500, and Update Now runs it through."
      >
        <div class="flex w-full max-w-2xl flex-col gap-4">
          <Segmented
            v-model="updateMoment"
            :options="updateMoments"
            size="sm"
          />
          <div class="@container rounded-xl border border-line bg-surface-dialog p-6">
            <GalleryUpdates :moment="updateMoment" />
          </div>
        </div>
      </GallerySection>

      <GallerySection
        title="Cloud"
        note="Only for the master, after Users. Subscription Machines, under Isolation, decides where an account without a proxy signs in: Shared puts them all on the Subscriptions machine, One per Account gives each one a machine of its own; an account that connects through a proxy always has its own. A choice changes only new sign-ins, which a toast says (One per Account starts there). Isolation:Simple Isolation gives each Cloud its own system and files and needs no root, gVisor a sandbox that also stops a program that tries to break out; one the server can't run stays in the menu, disabled, with the server's reason as its tooltip (No gVisor). A choice moves stopped Clouds now and running ones once they stop, which a toast says. gVisor the server has not downloaded says in its tooltip that choosing it downloads it, about 160 MB (gVisor To Download); choosing it puts the download in place of Isolation's description, on one line so the row keeps its height, with a bar beside the menu: the bytes received, then Starting gVisor… while the server restarts to run it, and Clouds stay on Simple Isolation until then (Downloading gVisor). Choosing Simple Isolation meanwhile cancels the download, with no toast, since no Cloud moves. A download that fails says why, cut to the line with the whole in its tooltip, and offers Try Again (Download Failed). Network Policy decides what the server's Clouds reach, and applies to gVisor only: on Simple Isolation it stays visible, disabled, and says why in place of its description, Custom's switches and list kept (Simple Isolation). The menu offers four common policies, No Network, Developer Services (the services builds download from), Internet Only, the default, and Internet and Private Network, whose description says a page the Cloud’s browser opens can reach internal services too; then, apart, Custom (Internet Only, Custom). Custom shows what it allows under the menu: three switches, Internet, Private Network with its four ranges, and Developer Services with the count of its domains, then Domains and Addresses, the entries the master adds, each a domain, git.example.com or *.example.com for the names under it, or an IPv4 address or network, either with an optional port, and says that while the internet is off only a listed name resolves; the entries are plain rows under one bare field, as a provider's models are under their filter: Enter in the field adds what it holds, and each row's button removes it. An entry is changed by removing it and adding it again. Choosing Custom from a common policy sets the switches to what that policy allows; another choice keeps Custom's switches and list for when it is chosen again. The stand-in server refuses what the real one does, and the field keeps what was typed with why under it: try 10.20.0.0/33, 10.20.0.7:70000, git.example.com:0, 127.0.0.1 or 169.254.169.254. With the machine manager away a change is stored and a toast says Clouds get it once the manager is back. The server itself, cloud metadata services and other people’s Clouds are never reachable."
      >
        <div class="flex w-full max-w-2xl flex-col gap-4">
          <Segmented
            v-model="cloudMoment"
            :options="cloudMoments"
            size="sm"
          />
          <div class="@container rounded-xl border border-line bg-surface-dialog p-6">
            <GalleryCloud :key="cloudMoment" :moment="cloudMoment" />
          </div>
        </div>
      </GallerySection>

      <GallerySection
        title="Proxies"
        note="For the master and admins, after Cloud (after Users for an admin). The proxies that subscription accounts can connect through: a rail of them beside the one selected, each named with its type and how many accounts use it. The rail’s + adds one at once, named Proxy, selected, and incomplete: the yellow dot and Incomplete stay until it has what it needs, a server and a port for SOCKS5, an outbound for sing-box, and no account is offered it until then. Each field saves as it is left. Secrets never come back: a stored password shows as dots and a stored outbound by what it connects to, vless example.com:443, and either is replaced by typing another. The stand-in server refuses what the real one does, and the field keeps what was typed with the server’s words under it: name one Tokyo, give one the server proxy example.com, or paste an outbound that isn’t JSON. Test asks the server to connect through the proxy and says the address the internet saw. Remove asks first, and the server refuses a proxy that accounts connect through and says how many (Tokyo, Frankfurt). Can’t Connect is a server whose machine manager has no sing-box: the page says why under its title, and Test says so too."
      >
        <div class="flex w-full max-w-3xl flex-col gap-4">
          <Segmented
            v-model="proxiesMoment"
            :options="proxiesMoments"
            size="sm"
          />
          <div class="@container h-[560px] rounded-xl border border-line bg-surface-dialog p-6">
            <GalleryProxies :key="proxiesMoment" :moment="proxiesMoment" />
          </div>
        </div>
      </GallerySection>

      <GallerySection
        title="Data & Privacy"
        note="The page behind the rail’s disabled Data & Privacy entry, whose controls are all deferred: diagnostics and delete-all. Exporting conversations and share links have no entry."
      >
        <GallerySpecimen variant="Page" wide>
          <div class="w-full max-w-2xl">
            <GallerySettingsFull tab="data" :state="full" />
          </div>
        </GallerySpecimen>
      </GallerySection>

      <GallerySection
        title="Full Agent Settings"
        note="A stress test: expiring auth, an unreachable local model, a quota nearly spent, disabled entries, nested rows, long paths. Usage shows the last snapshot the backend announced; showing it asks the vendor nothing. Refresh usage asks again and spins its button until the answer."
      >
        <GalleryOverlayWell size="tall">
          <Button v-if="!fullOpen" size="md" @click="fullOpen = true">Open</Button>
          <SettingsDialog
            v-slot="{ section }"
            v-model:tab="fullTab"
            @reselect="fullReselects += 1"
            :is-open="fullOpen"
            :overlay-store="appOverlayStore"
            :account="account"
            :sections="sections"
            @close="fullOpen = false"
          >
            <GallerySettingsFull :key="fullReselects" :tab="section ?? ''" :state="full" />
          </SettingsDialog>
        </GalleryOverlayWell>
      </GallerySection>

      <GallerySection
        title="Account · Server Without Mail"
        note="A server with no mail sender cannot send the code an email change needs: the Email row says so from the start and its Change is off, its tooltip saying why. Clearing the display name says under the field what it needs and keeps the empty field; Escape gives the field its name back."
      >
        <div class="max-w-3xl rounded-xl border border-line bg-surface-dialog p-6">
          <SettingsAccount
            v-model:name="noMail.name"
            :overlay-store="appOverlayStore"
            account-id="alex"
            email="alex@example.com"
            email-unavailable
            :email-phase="{ kind: 'form', currentEmail: 'alex@example.com' }"
            :password-phase="{ kind: 'form' }"
            :sessions="noMailSessions"
            @change-password="productWould('Open Change Password')"
            @submit-email="productWould('Send the Code')"
            @verify-email="productWould('Check the Code')"
            @resend-email="productWould('Send Another Code')"
            @submit-password="productWould('Change the Password')"
            @sign-out="productWould('Sign Out')"
            @delete-account="productWould('Delete the Account')"
          />
        </div>
      </GallerySection>

      <GallerySection
        title="Agent · Chosen Model Gone"
        note="The small model the user chose is no longer listed: the warning says so, and the backend resolves Automatic until it is back. Choosing another model or Automatic clears it."
      >
        <div class="max-w-3xl rounded-xl border border-line bg-surface p-6">
          <GalleryAgent :state="smallModelGone" />
        </div>
      </GallerySection>

      <GallerySection
        title="Agent · Only the conversation’s provider"
        note="With small requests kept on the conversation’s provider, the page cannot know which model Automatic resolves to, so it reads Automatic alone. Turning the switch off names it again, after Automatic in smaller secondary text."
      >
        <div class="max-w-3xl rounded-xl border border-line bg-surface p-6">
          <GalleryAgent :state="smallModelSameProvider" />
        </div>
      </GallerySection>

      <GallerySection
        title="Subagents · Off"
        note="Subagents turned off: no agent spawns, and the profiles stay, muted, and can still be edited. The rail holds General Settings, with the switch and the limits, then the profiles; a profile opens beside it and saves each field as it is left. New Profile creates one at once and opens it, its description missing. ⌘-click and Shift-click select several profiles, which the detail names and deletes together. The disabled archivist’s model is gone, so its entry carries a yellow dot, and the scout’s effort is no longer offered."
      >
        <div class="h-[36rem] max-w-4xl rounded-xl border border-line bg-surface p-6">
          <GallerySubagents :state="subagentsOff" />
        </div>
      </GallerySection>

      <GallerySection
        title="Credentials"
        note="About two hundred credentials in a wide rail beside the one selected. The rail searches names, notes and visible values; Sort By orders it by name, use or addition, under letter or age headings that stay at the top while the list scrolls. An entry’s second line is its first visible value, else its note. ⌘-click and Shift-click select several, which the detail deletes together; on a phone, Select does. New Credential creates one at once, with a missing password, and opens it. Every field saves as it is left. Edit a field’s name in place. Show reveals only the secret you’re typing. A stored secret shows dots without a Show button, and a field emptied is missing again. A name another credential has is refused under Name. Every write waits a beat."
      >
        <div class="h-[36rem] max-w-4xl rounded-xl border border-line bg-surface p-6">
          <GalleryCredentials :state="full.credentials" />
        </div>
      </GallerySection>

      <GallerySection
        title="Credentials · Empty"
        note="No credential yet. New Credential creates one and opens it."
      >
        <div class="h-80 max-w-4xl rounded-xl border border-line bg-surface p-6">
          <GalleryCredentials :state="noCredentials" />
        </div>
      </GallerySection>




      <GallerySection
        title="Full · Narrow"
        note="A phone-width window: the dialog fills it edge to edge with square corners and no scrim around it, the close button stays in its corner. It opens on the list of sections; a section slides over it as its own page with Settings to go back, and slides away again, and Providers opens on its list of providers, not on one of them."
      >
        <GalleryOverlayWell size="narrow">
          <Button v-if="!fullNarrowOpen" size="md" @click="fullNarrowOpen = true">Open</Button>
          <SettingsDialog
            v-slot="{ section }"
            v-model:tab="fullNarrowTab"
            @reselect="fullReselects += 1"
            :is-open="fullNarrowOpen"
            :overlay-store="appOverlayStore"
            :account="account"
            :sections="sections"
            @close="fullNarrowOpen = false"
          >
            <GallerySettingsFull :key="fullReselects" :tab="section ?? ''" :state="full" />
          </SettingsDialog>
        </GalleryOverlayWell>
      </GallerySection>

      <GallerySection
        title="Skills · Every State"
        note="Every source state and every skill state, pinned, in a tab of the Work workspace, under Use skills on devices, on: Global’s sources, then Work’s; Personal’s writing-kit stays out of sight, yet its outline keeps Work’s drafts › outline off, a taken name in another place. Add Source… of each group adds to that place, and adding a repository another place has says which. Fetchers: the Server; alex-mbp, by an SSH address only a device’s keys open; build-01, offline, so archive waits for it and its Update is off; and a device no longer paired, which missing asks to replace. Each pack’s first row chooses its fetcher. Sources: all on, some on, all off, updating, update available, failed after a good fetch (keeps its skills), first fetch failed (no commit, no skills), skipped files. Skills, in web-kit: on, off, a warning, a taken name, never offered to the agent. Saved in Jush: label-printer has five versions, whose history its row opens; invoice-check is off; review is off since review-kit’s has its name; Work’s standup is in its own group. Every control acts on the showcase’s own state."
      >
        <GallerySpecimen variant="Wide" wide>
          <div class="w-full rounded-xl border border-line bg-surface-dialog p-6">
            <GallerySkillsShowcase />
          </div>
        </GallerySpecimen>
        <GallerySpecimen variant="Narrow · 360px">
          <div class="w-[360px] max-w-full rounded-xl border border-line bg-surface-dialog p-4">
            <GallerySkillsShowcase />
          </div>
        </GallerySpecimen>
      </GallerySection>

      <GallerySection
        title="Search · Every State"
        note="Each state, pinned: search off and fetch on, as a new user finds them, nothing connected, so searches would go anonymously; both on; signed in with an email; signed in where Exa names none, with a key saved, which searches use; a key saved while Exa’s rate limit kept it from being checked, which the next search decides; a key Exa refused, the typed key kept in the field; and a key typed for Exa to check, whose Save works until Exa answers. Every control acts on its own specimen’s state, and Sign In says what the product would open."
      >
        <GallerySpecimen variant="Not Connected" wide>
          <div class="w-full rounded-xl border border-line bg-surface-dialog p-6">
            <GalleryWebSearchShowcase :state="{ account: null, key: null, inUse: 'anonymous' }" />
          </div>
        </GallerySpecimen>
        <GallerySpecimen variant="Signed In, Search On" wide>
          <div class="w-full rounded-xl border border-line bg-surface-dialog p-6">
            <GalleryWebSearchShowcase
              :state="{ account: { email: 'alex@example.com' }, key: null, inUse: 'account' }"
              :features="{ search: true, fetch: true }"
            />
          </div>
        </GallerySpecimen>
        <GallerySpecimen variant="Signed In, Key Saved" wide>
          <div class="w-full rounded-xl border border-line bg-surface-dialog p-6">
            <GalleryWebSearchShowcase :state="{ account: { email: null }, key: { lastFour: '7f3a', unchecked: null }, inUse: 'key' }" />
          </div>
        </GallerySpecimen>
        <GallerySpecimen variant="Key Not Checked" wide>
          <div class="w-full rounded-xl border border-line bg-surface-dialog p-6">
            <GalleryWebSearchShowcase
              :state="{ account: null, key: { lastFour: '7f3a', unchecked: 'Exa’s rate limit was reached' }, inUse: 'key' }"
            />
          </div>
        </GallerySpecimen>
        <GallerySpecimen variant="Key Refused" wide>
          <div class="w-full rounded-xl border border-line bg-surface-dialog p-6">
            <GalleryWebSearchShowcase
              :state="{ account: null, key: null, inUse: 'anonymous' }"
              draft="exa_12ab"
              :key-problem="webSearchText('refusals.keyRefused')"
            />
          </div>
        </GallerySpecimen>
        <GallerySpecimen variant="Checking a Key · Press Save" wide>
          <div class="w-full rounded-xl border border-line bg-surface-dialog p-6">
            <GalleryWebSearchShowcase
              :state="{ account: { email: 'alex@example.com' }, key: null, inUse: 'account' }"
              draft="b81c0f2e-55aa-4c3e-9d21-7f3a"
              slow
            />
          </div>
        </GallerySpecimen>
        <GallerySpecimen variant="Narrow · 360px">
          <div class="w-[360px] max-w-full rounded-xl border border-line bg-surface-dialog p-4">
            <GalleryWebSearchShowcase :state="{ account: { email: 'alex@example.com' }, key: { lastFour: '7f3a', unchecked: null }, inUse: 'key' }" />
          </div>
        </GallerySpecimen>
      </GallerySection>

      <GallerySection
        title="Search · Calls"
        note="The page over a web plugin of its own. Web Search and Web Fetch switch at once, from their defaults, search off and fetch on. Sign In waits for the plugin, says the product would open Exa’s sign-in page in a new tab, and the account is signed in a moment later, as Exa’s callback would. Save checks the key with one search: one shorter than 16 characters is refused under the field, keeping what was typed; a longer one is saved and shown by its last four characters, and In Use follows. Sign Out and Remove each wait for their call."
      >
        <GallerySpecimen variant="Wide" wide>
          <div class="w-full rounded-xl border border-line bg-surface-dialog p-6">
            <GalleryWebSearchCalls />
          </div>
        </GallerySpecimen>
      </GallerySection>

      <GallerySection
        title="Simulators"
        note="The simulators plugin’s page over a plugin of its own. Human input starts off, as a new user finds it, and turns on or off after a beat, its switch working until then. The agent has no command for it. Each connected device lists the phones its adb knows: one ready, one on a cable, which has no Disconnect, one whose person has not allowed debugging and one offline; a device without phones says so. Disconnect works until its phone is gone from the list. Connect a Phone… opens the dialog: a phone reads each QR code after five seconds; studio-pc doesn’t find the phone it paired, so the dialog asks for its address; the pairing code 000000 is refused, and nothing answers at port 9. In the narrow one, studio-pc’s phones can’t be read at first, and Retry reads them."
      >
        <GallerySpecimen variant="Wide" wide>
          <div class="w-full rounded-xl border border-line bg-surface-dialog p-6">
            <GallerySimulatorsSettings />
          </div>
        </GallerySpecimen>
        <GallerySpecimen variant="On, Narrow · 360px">
          <div class="w-[360px] max-w-full rounded-xl border border-line bg-surface-dialog p-4">
            <GallerySimulatorsSettings human-input :failing="['studio']" />
          </div>
        </GallerySpecimen>
      </GallerySection>

      <GallerySection
        title="Skills · Calls and Unreadable States"
        note="A control waits for its call’s answer, success or failure, and then shows the plugin’s state again: Use skills on devices starts off and turns on or off after a beat. Turning on web-kit’s review is refused, since review-kit’s review is on: a toast says why and the switch stays off. Backend of an Earlier Build sends the plugin’s state without updateAvailable, as a backend from before that field would: a toast says once, in plain words, that the page cannot read the plugin’s data, the browser console names the missing field, the page keeps the last state it read, and every control still waits only for its own answer."
      >
        <GallerySpecimen variant="Wide" wide>
          <div class="w-full rounded-xl border border-line bg-surface-dialog p-6">
            <GallerySkillsCalls />
          </div>
        </GallerySpecimen>
      </GallerySection>
    </template>

  </div>
</template>
