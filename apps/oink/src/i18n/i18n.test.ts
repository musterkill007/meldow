// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { CATALOGS, LANGUAGES, formatList, formatNumber, languageName, resolveLanguage, secondaryName, setLanguage, tr } from '.';
import type { Message, MessageKey } from '.';
import { sourceText } from './catalog';
import { en } from './messages/en';

afterEach(() => { delete window.__OINK_SYSTEM_LANGUAGES__; vi.restoreAllMocks(); setLanguage('en'); });

describe('automatic language', () => {
  it.each(['zh', 'zh-Hans', 'zh-Hans-CN', 'zh-CN', 'zh-SG', 'ZH_cn'])('maps %s to Simplified Chinese', system => {
    expect(resolveLanguage('auto', system)).toBe('zh-Hans');
  });
  it.each(['zh-Hant', 'zh-Hant-CN', 'zh-TW', 'zh-HK', 'zh-MO', 'zh-Hant-HK', 'en-US', 'fr', 'ja-JP', 'ko-KR', '', 'zhx', 'zh-XX'])('maps %s to English', system => {
    expect(resolveLanguage('auto', system)).toBe('en');
  });
  it('honors preferred-language order and explicit choices', () => {
    expect(resolveLanguage('auto', ['en-US', 'zh-CN'])).toBe('en');
    expect(resolveLanguage('auto', ['zh-CN', 'en-US'])).toBe('zh-Hans');
    expect(resolveLanguage('auto', ['zh-Hant', 'zh-CN'])).toBe('en');
    expect(resolveLanguage('auto', [])).toBe('en');
    expect(resolveLanguage('en', ['zh-CN'])).toBe('en');
    expect(resolveLanguage('zh-Hans', ['en-US'])).toBe('zh-Hans');
    // A choice saved by a version that had more languages is no longer one.
    expect(resolveLanguage('ja', ['zh-CN'])).toBe('en');
  });
  it('uses the native macOS/Windows list even when the webview reports English', () => {
    vi.spyOn(navigator, 'language', 'get').mockReturnValue('en-US');
    vi.spyOn(navigator, 'languages', 'get').mockReturnValue(['en-US']);
    window.__OINK_SYSTEM_LANGUAGES__ = ['zh-CN', 'en-US'];
    setLanguage('auto');
    expect(document.documentElement.lang).toBe('zh-Hans');
    expect(tr('通用')).toBe('通用');
  });
  it('uses browser preferences when running without a native shell', () => {
    vi.spyOn(navigator, 'language', 'get').mockReturnValue('en-US');
    vi.spyOn(navigator, 'languages', 'get').mockReturnValue(['zh-CN', 'en-US']);
    setLanguage('auto');
    expect(document.documentElement.lang).toBe('zh-Hans');
  });
});

const placeholders = (text: string) => [...new Set(text.match(/\{\d+\}/g) ?? [])].sort();
const forms = (message: Message) => typeof message === 'string' ? [message] : Object.entries(message).filter(([k]) => k !== 'plural').map(([, v]) => v as string);
const keys = Object.keys(en) as MessageKey[];

describe('catalog completeness', () => {
  it.each(Object.keys(CATALOGS) as (keyof typeof CATALOGS)[])('%s has exactly the reference keys', language => {
    expect(Object.keys(CATALOGS[language]).sort()).toEqual([...keys].sort());
  });
  it.each(Object.keys(CATALOGS) as (keyof typeof CATALOGS)[])('%s keeps every placeholder and uses only its plural categories', language => {
    const categories = new Set(new Intl.PluralRules(language).resolvedOptions().pluralCategories);
    for (const key of keys) {
      const message: Message = CATALOGS[language][key];
      for (const form of forms(message)) {
        expect(form.trim(), `${language} ${key}`).not.toBe('');
        expect(placeholders(form), `${language} ${key}: ${form}`).toEqual(placeholders(sourceText(key)));
      }
      if (typeof message !== 'string') {
        expect(Number.isInteger(message.plural) && message.plural >= 0, `${language} ${key}`).toBe(true);
        for (const category of Object.keys(message).filter(k => k !== 'plural')) expect(categories.has(category as Intl.LDMLPluralRule), `${language} ${key}: ${category}`).toBe(true);
      }
    }
  });
});

describe.each(['en', 'zh-Hans'] as const)('counted messages in %s', language => {
  it.each([0, 1, 2, 1.5])('agrees with a count of %s', count => {
    setLanguage(language);
    const plural = count === 1 ? '' : 's';
    const expected = {
      en: [`Latency ${count} millisecond${plural}`, `${count} second${plural} ago`, `minute${plural}`, `${count} operation${plural} ${count === 1 ? 'is' : 'are'} still pending and will be interrupted.`],
      'zh-Hans': [`延迟 ${count} 毫秒`, `${count} 秒前`, '分钟', `还有 ${count} 项操作未完成，退出会中断它们。`],
    }[language];
    expect([tr('延迟 {0} 毫秒', count), tr('{0} 秒前', count), tr('分钟', count), tr('还有 {0} 项操作未完成，退出会中断它们。', count)]).toEqual(expected);
  });
  it('keeps measurement symbols invariant', () => {
    setLanguage(language);
    for (const count of [0, 1, 2]) expect(tr('{0}，在线，延迟 {1} ms', 'Remote', count)).toMatch(new RegExp(`Remote.*${count} ?ms$`));
  });
  it('shows the context-free source text and its translation', () => {
    setLanguage(language);
    expect(tr('state|关闭')).toBe({ en: 'Off', 'zh-Hans': '关闭' }[language]);
  });
});

it('does not interpret placeholders inside interpolated device names', () => {
  setLanguage('en');
  expect(tr('{0} {1} 毫秒', '{1}', 1)).toBe('{1} 1 millisecond');
});

it('formats numbers, lists and language names for the active language', () => {
  setLanguage('en');
  expect(formatNumber(1234.5, { maximumFractionDigits: 1 })).toBe('1,234.5');
  expect(formatList(['A', 'B', 'C'])).toBe('A, B, and C');
  expect(languageName('zh-Hans')).toBe('Simplified Chinese');
  setLanguage('zh-Hans');
  expect(formatList(['A', 'B', 'C'])).toBe('A、B和C');
  expect(languageName('en')).toBe('英语');
});

it('lists every language under its own name, with a secondary name only when it differs', () => {
  expect(LANGUAGES.map(l => l.autonym)).toEqual(['简体中文', 'English']);
  setLanguage('zh-Hans');
  expect(LANGUAGES.map(secondaryName)).toEqual([undefined, '英语']);
});
