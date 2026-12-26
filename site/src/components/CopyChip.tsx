import { useState } from 'react'
import { Check, Copy } from 'lucide-react'

export default function CopyChip({ text, className = '' }: { text: string; className?: string }) {
  const [copied, setCopied] = useState(false)

  const copy = async () => {
    let ok = false
    try {
      await navigator.clipboard.writeText(text)
      ok = true
    } catch {
      const ta = document.createElement('textarea')
      ta.value = text
      ta.style.position = 'fixed'
      ta.style.opacity = '0'
      document.body.appendChild(ta)
      ta.select()
      try { ok = document.execCommand('copy') } catch { ok = false }
      document.body.removeChild(ta)
    }
    if (ok) {
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1500)
    }
  }

  return (
    <button
      type="button"
      onClick={copy}
      className={`${className} ${copied ? 'is-copied' : ''}`}
      aria-label={`复制 ${text}`}
      title={`复制：${text}`}
    >
      {copied ? <Check size={13} /> : <Copy size={12} className="copy-ic" />}
      <span>{copied ? '已复制' : text}</span>
    </button>
  )
}
