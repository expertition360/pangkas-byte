const KIB = 1024
const MIB = KIB * 1024
const GIB = MIB * 1024
const TIB = GIB * 1024
const PIB = TIB * 1024
const EIB = PIB * 1024

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes)) return '0 B'
  const sign = bytes < 0 ? '-' : ''
  const abs = Math.abs(bytes)

  if (abs >= EIB) return `${sign}${(abs / EIB).toFixed(1)} EB`
  if (abs >= PIB) {
    const value = abs / PIB
    if (Number(value.toFixed(1)) >= 1024) {
      return `${sign}${(abs / EIB).toFixed(1)} EB`
    }
    return `${sign}${value.toFixed(1)} PB`
  }
  if (abs >= TIB) {
    const value = abs / TIB
    if (Number(value.toFixed(1)) >= 1024) {
      return `${sign}${(abs / PIB).toFixed(1)} PB`
    }
    return `${sign}${value.toFixed(1)} TB`
  }
  if (abs >= GIB) {
    const value = abs / GIB
    if (Number(value.toFixed(1)) >= 1024) {
      return `${sign}${(abs / TIB).toFixed(1)} TB`
    }
    return `${sign}${value.toFixed(1)} GB`
  }
  if (abs >= MIB) {
    const rounded = Math.round(abs / MIB)
    if (rounded >= 1024) return `${sign}${(abs / GIB).toFixed(1)} GB`
    return `${sign}${rounded} MB`
  }
  if (abs >= KIB) {
    const rounded = Math.round(abs / KIB)
    if (rounded >= 1024) return `${sign}${Math.round(abs / MIB)} MB`
    return `${sign}${rounded} KB`
  }
  return `${sign}${Math.round(abs)} B`
}
