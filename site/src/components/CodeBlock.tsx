import { useEffect, useRef, useState } from 'react'
import { Check, Copy } from 'lucide-react'

interface Props {
  code: string
  title?: string
}

export default function CodeBlock({ code, title }: Props) {
  const [copied, setCopied] = useState(false)
  const timerRef = useRef<number | null>(null)

  useEffect(() => {
    return () => {
      if (timerRef.current !== null) window.clearTimeout(timerRef.current)
    }
  }, [])

  const copy = async () => {
    let ok = false
    try {
      await navigator.clipboard.writeText(code)
      ok = true
    } catch {
      const ta = document.createElement('textarea')
      ta.value = code
      ta.style.position = 'fixed'
      ta.style.opacity = '0'
      document.body.appendChild(ta)
      ta.select()
      try {
        ok = document.execCommand('copy')
      } catch {
        ok = false
      }
      document.body.removeChild(ta)
    }
    if (ok) {
      setCopied(true)
      if (timerRef.current !== null) window.clearTimeout(timerRef.current)
      timerRef.current = window.setTimeout(() => setCopied(false), 1800)
    }
  }

  return (
    <div className="cb-root">
      <div className="cb-head">
        <span className="cb-title">{title ?? 'code'}</span>
        <button type="button" onClick={copy} className="cb-copy" aria-label="复制代码" data-copied={copied}>
          {copied ? <Check size={14} /> : <Copy size={14} />}
          <span>{copied ? '已复制' : '复制'}</span>
        </button>
      </div>
      <pre className="cb-pre"><code>{code}</code></pre>
    </div>
  )
}
