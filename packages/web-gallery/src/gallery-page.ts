import { computed, ref } from 'vue'

/**
 * Where the specimens' views run: the web app, where every control shows, or
 * a program's page of one conversation, which shows the controls of the
 * operations its program gave it alone (`page-operations.ts`), no title and
 * no Save for Later.
 */
export type GalleryPage = 'webApp' | 'programNone' | 'programSome'

export const galleryPage = ref<GalleryPage>('webApp')

/** Whether the views run on a program's page. */
export const onProgramPage = computed(() => galleryPage.value !== 'webApp')
