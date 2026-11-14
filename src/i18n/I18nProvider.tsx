import { useState, useEffect, useCallback, type ReactNode } from 'react'
import { getConfig, updateConfig } from '../api/config'
import { I18nContext } from './I18nContext'
import { setI18nLang } from './translate'
import type { Lang } from './types'
import zh from './zh'
import en from './en'
import ja from './ja'
import ko from './ko'

const TRANSLATIONS: Record<Lang, Record<string, string>> = { zh, en, ja, ko }

export function I18nProvider({ children }: { children: ReactNode }) {
    const [lang, setLangState] = useState<Lang>('zh')

    useEffect(() => {
        getConfig().then(c => {
            if (c.language === 'en' || c.language === 'zh' || c.language === 'ja' || c.language === 'ko') {
                setLangState(c.language as Lang)
            }
        }).catch(() => {})
    }, [])

    // 同步模块级语言，使非组件模块的 translate() 与界面一致。
    useEffect(() => {
        setI18nLang(lang)
    }, [lang])

    const setLang = useCallback(async (l: Lang) => {
        setLangState(l)
        await updateConfig({ language: l })
    }, [])

    const t = useCallback((key: string, params?: Record<string, string | number>) => {
        let str = TRANSLATIONS[lang][key] ?? key
        if (params) {
            for (const [k, v] of Object.entries(params)) {
                str = str.replace(`{${k}}`, String(v))
            }
        }
        return str
    }, [lang])

    return (
        <I18nContext.Provider value={{ t, lang, setLang }}>
            {children}
        </I18nContext.Provider>
    )
}
