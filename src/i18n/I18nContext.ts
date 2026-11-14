import { createContext } from 'react'
import type { Lang } from './types'

export interface I18nContextType {
  t: (key: string, params?: Record<string, string | number>) => string
  lang: Lang
  setLang: (lang: Lang) => void
}

export const I18nContext = createContext<I18nContextType>({
  t: (k: string) => k,
  lang: 'zh',
  setLang: () => {},
})
