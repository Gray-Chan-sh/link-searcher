import zh from './zh'
import en from './en'
import ja from './ja'
import ko from './ko'
import type { Lang } from './types'

const translations: Record<Lang, Record<string, string>> = { zh, en, ja, ko }

let currentLang: Lang = 'zh'

export function setI18nLang(l: Lang) {
  currentLang = l
}

export function translate(key: string, params?: Record<string, string | number>): string {
  let str = translations[currentLang][key] ?? key
  if (params) {
    for (const [k, v] of Object.entries(params)) {
      str = str.replace(`{${k}}`, String(v))
    }
  }
  return str
}
