export const CACHE_WARMING_LEVELS = ['conservative', 'balanced', 'aggressive'] as const;
export type CacheWarmingLevel = (typeof CACHE_WARMING_LEVELS)[number];
export const DEFAULT_CACHE_WARMING_LEVEL: CacheWarmingLevel = 'balanced';

export const CACHE_WARMING_MAX_HOURS_CHOICES = [2, 4, 8, 12] as const;
export type CacheWarmingMaxHours = (typeof CACHE_WARMING_MAX_HOURS_CHOICES)[number];
export const DEFAULT_CACHE_WARMING_MAX_HOURS: CacheWarmingMaxHours = 12;

/** The stored strength, or the default when absent or not one of the choices. */
export function normalizeCacheWarmingLevel(value: unknown): CacheWarmingLevel {
  return CACHE_WARMING_LEVELS.includes(value as CacheWarmingLevel)
    ? (value as CacheWarmingLevel)
    : DEFAULT_CACHE_WARMING_LEVEL;
}

/** The stored keep time in hours, or the default when absent or not one of the choices. */
export function normalizeCacheWarmingMaxHours(value: unknown): CacheWarmingMaxHours {
  return CACHE_WARMING_MAX_HOURS_CHOICES.includes(value as CacheWarmingMaxHours)
    ? (value as CacheWarmingMaxHours)
    : DEFAULT_CACHE_WARMING_MAX_HOURS;
}
