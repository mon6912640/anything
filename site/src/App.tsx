import { useState } from 'react'
import type { KeyboardEvent as ReactKeyboardEvent } from 'react'
import { ArrowRight, ArrowUpRight, Check, Download } from 'lucide-react'
import CodeBlock from './components/CodeBlock'
import CopyChip from './components/CopyChip'
import { CMD_SNIPPETS, LINKS, SYNTAX_LIST, VS_EVERYTHING } from './data/content'
import './site.css'

const img = (n: string) => `${import.meta.env.BASE_URL}${n}`

const filterTabs = [
  { id: 'dlg', label: '预设筛选弹窗', src: 'images/filter-dialog.png', w: 662, h: 271, alt: '筛选搜索弹窗实拍，10 个彩色预设标签' },
  { id: 'list', label: '条件卡片列表', src: 'images/cards-list-only.png', w: 866, h: 236, alt: '主界面条件卡片列表实拍' },
] as const

export default function App() {
  const [ftIdx, setFtIdx] = useState(0)
  const [cliTab, setCliTab] = useState<'powershell' | 'cmd' | 'python'>('powershell')

  const onFilterTabKey = (e: ReactKeyboardEvent<HTMLButtonElement>, i: number) => {
    if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return
    e.preventDefault()
    const next = e.key === 'ArrowRight' ? (i + 1) % filterTabs.length : (i - 1 + filterTabs.length) % filterTabs.length
    setFtIdx(next)
    document.getElementById(`da-ftab-${filterTabs[next].id}`)?.focus()
  }

  return (
    <div className="da-page">
      {/* 顶部简洁白底导航 */}
      <header className="da-header">
        <div className="da-shell da-header-in">
          <a href="#top" className="da-brand">
            <img src={img('icon-32.png')} width="30" height="30" alt="" />
            <span>anything</span>
          </a>
          <nav className="da-nav" aria-label="主导航">
            <a href="#da-filters">筛选卡片</a>
            <a href="#da-preview">看图预览</a>
            <a href="#da-vs">与 Everything 对比</a>
            <a href="#da-cli">命令行 ae</a>
          </nav>
          <a href={LINKS.releaseLatest} target="_blank" rel="noopener noreferrer" className="da-nav-cta">
            免费下载
          </a>
        </div>
      </header>

      {/* Hero：左大字荧光笔高亮 + 右双窗口叠放在浅蓝有机色块上 */}
      <section className="da-hero" id="top">
        <div className="da-shell da-hero-grid">
          <div className="da-hero-copy">
            <div className="da-eyebrow"><span className="da-eyebrow-dot" />Windows 本地文件搜索工具</div>
            <h1>
              不用管理员权限，
              <br />
              也能<span className="da-hl">秒搜整台电脑</span>
            </h1>
            <p className="da-lead">
              解压即用、不装服务。拼音首字母直接搜中文，彩色卡片边搜边筛，内置 PSD 预览。
            </p>
            <div className="da-hero-btns">
              <a href={LINKS.releaseLatest} target="_blank" rel="noopener noreferrer" className="da-btn-hero">
                <Download size={22} />
                <span className="da-btn-lines">
                  <strong>下载 Windows 便携版</strong>
                  <small>v0.3.8 · 约 2.2 MB · 免安装</small>
                </span>
              </a>
              <a href={LINKS.repo} target="_blank" rel="noopener noreferrer" className="da-gh-link">
                GitHub <ArrowUpRight size={15} />
              </a>
            </div>
            <div className="da-tags">
              <span>拼音首字母</span>
              <span>条件卡片</span>
              <span>PSD 预览</span>
              <span>ae 命令行</span>
            </div>
          </div>

          <div className="da-hero-visual" aria-label="真实软件界面展示">
            <div className="da-blob da-blob-blue" aria-hidden="true" />
            <span className="da-deco da-deco-y" aria-hidden="true" />
            <span className="da-deco da-deco-g" aria-hidden="true" />
            <div className="da-win-back">
              <img src={img('images/cards-and-preview.png')} alt="anything 主界面真实运行截图，带条件卡片和 PSD 预览面板" width={1224} height={768} fetchPriority="high" />
            </div>
            <div className="da-win-front">
              <img src={img('images/cards-query-list-only.png')} alt="叠加关键词与条件卡片筛选后的真实结果列表" width={866} height={182} loading="lazy" />
            </div>
          </div>
        </div>
      </section>

      {/* 性能数字条 */}
      <section className="da-stats-band" aria-label="性能实测">
        <div className="da-shell da-stats-grid">
          <div><strong>~11<small>ms</small></strong><span>207 万索引取前 20 条</span></div>
          <div><strong>~5<small>ms</small></strong><span>指定目录关键词查询</span></div>
          <div><strong>&lt;1<small>s</small></strong><span>重启加载索引即可搜</span></div>
          <div><strong>0.15<small>s</small></strong><span>90 万结果一次列出</span></div>
        </div>
      </section>

      {/* 左右交替展示 1：条件卡片 */}
      <section className="da-feature" id="da-filters">
        <div className="da-shell da-f-row">
          <div className="da-f-copy">
            <span className="da-tag da-tag-green">彩色条件卡片</span>
            <h2>筛选条件摆上台面，<br />点一下就撤销</h2>
            <ul>
              <li><Check size={16} />扩展名、大小、时间叠成彩色卡片</li>
              <li><Check size={16} />不懂语法？点预设标签填中文表单</li>
              <li><Check size={16} />临时排除不写配置，重启自动恢复</li>
            </ul>
          </div>
          <div className="da-f-visual">
            <div className="da-blob da-blob-mint" aria-hidden="true" />
            <div className="da-stage-card">
              <div className="da-mini-tabs" role="tablist" aria-label="筛选功能图切换">
                {filterTabs.map((t, i) => (
                  <button
                    key={t.id}
                    id={`da-ftab-${t.id}`}
                    type="button"
                    role="tab"
                    aria-selected={i === ftIdx}
                    onClick={() => setFtIdx(i)}
                    onKeyDown={(e) => onFilterTabKey(e, i)}
                  >
                    {t.label}
                  </button>
                ))}
              </div>
              <img src={img(filterTabs[ftIdx].src)} width={filterTabs[ftIdx].w} height={filterTabs[ftIdx].h} alt={filterTabs[ftIdx].alt} loading="lazy" className="da-stage-img" />
            </div>
          </div>
        </div>
      </section>

      {/* 左右交替展示 2：PSD 看图 */}
      <section className="da-feature da-feature-alt" id="da-preview">
        <div className="da-shell da-f-row da-f-row-rev">
          <div className="da-f-copy">
            <span className="da-tag da-tag-cyan">内置看图预览</span>
            <h2>看 PSD，<br />不用开 Photoshop</h2>
            <ul>
              <li><Check size={16} />按 F3 开关右侧预览面板</li>
              <li><Check size={16} />PSD / DDS / TGA / SVG 内置解码</li>
              <li><Check size={16} />透明底铺棋盘格，切图后台解码</li>
            </ul>
          </div>
          <div className="da-f-visual">
            <div className="da-blob da-blob-cyan" aria-hidden="true" />
            <div className="da-portrait-wrap">
              <img src={img('images/psd-logo-preview-pane.png')} alt="预览面板展示透明底 Logo PSD 的棋盘格效果" width={350} height={602} loading="lazy" />
            </div>
          </div>
        </div>
      </section>

      {/* 左右交替展示 3：右键排除 */}
      <section className="da-feature">
        <div className="da-shell da-f-row">
          <div className="da-f-copy">
            <span className="da-tag da-tag-rose">顺手排除干扰</span>
            <h2>右键一划，<br />烦人的目录不见了</h2>
            <ul>
              <li><Check size={16} />临时排除：本次有效，重启恢复</li>
              <li><Check size={16} />永久排除：界面与 ae 同步生效</li>
              <li><Check size={16} />Esc 递进：清卡片 → 清词 → 隐藏</li>
            </ul>
          </div>
          <div className="da-f-visual">
            <div className="da-blob da-blob-rose" aria-hidden="true" />
            <div className="da-stage-card da-stage-menu">
              <img src={img('images/context-menu-only.png')} width={708} height={440} alt="结果右键菜单实拍，含搜索所在目录、筛选搜索和临时永久排除" loading="lazy" className="da-stage-img" />
            </div>
          </div>
        </div>
      </section>

      {/* 对比 + 语法 */}
      <section className="da-band" id="da-vs">
        <div className="da-shell">
          <div className="da-band-head">
            <div>
              <span className="da-tag da-tag-blue">坦诚对比</span>
              <h2>和 Everything 比</h2>
            </div>
            <p>首次扫盘比读 MFT 慢一些，换来免权限、免服务和中文筛选体验</p>
          </div>
          <div className="da-table-card">
            <table className="da-table">
              <thead>
                <tr><th>对比项</th><th>Everything</th><th>anything</th></tr>
              </thead>
              <tbody>
                {VS_EVERYTHING.map((r) => (
                  <tr key={r.aspect}>
                    <th scope="row">{r.aspect}</th>
                    <td>{r.other}</td>
                    <td>{r.ours}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          <div className="da-syntax-strip">
            <span className="da-syntax-label">常用语法 · 点击复制：</span>
            {SYNTAX_LIST.slice(0, 8).map((s) => <CopyChip key={s.q} text={s.q} className="da-copy-chip" />)}
          </div>
        </div>
      </section>

      {/* ae CLI */}
      <section className="da-cli-sec" id="da-cli">
        <div className="da-shell da-cli-grid">
          <div className="da-f-copy">
            <span className="da-tag da-tag-blue">ae.exe 命令行</span>
            <h2>也能交给脚本调用</h2>
            <ul>
              <li><Check size={16} />与界面一致的搜索语法</li>
              <li><Check size={16} />支持 JSON / CSV / 分页输出</li>
              <li><Check size={16} />已被启动器 MxRun 用作文件搜索后端</li>
            </ul>
          </div>
          <div>
            <div className="da-mini-tabs da-cli-tabs" role="tablist" aria-label="代码示例语言">
              {([['powershell', 'PowerShell'], ['cmd', 'CMD'], ['python', 'Python']] as const).map(([id, label]) => (
                <button key={id} type="button" role="tab" aria-selected={cliTab === id} onClick={() => setCliTab(id)}>
                  {label}
                </button>
              ))}
            </div>
            <CodeBlock code={CMD_SNIPPETS[cliTab]} title={cliTab === 'powershell' ? 'query.ps1' : cliTab === 'cmd' ? 'query.bat' : 'pipe_query.py'} />
          </div>
        </div>
      </section>

      {/* 底部蓝色 CTA */}
      <section className="da-cta-wrap">
        <div className="da-shell">
          <div className="da-cta-card">
            <div>
              <h2>解压就能搜，数据全在本机</h2>
              <p>免费开源（MIT）· 无需安装 · 适合内网与离线电脑</p>
            </div>
            <a href={LINKS.releaseLatest} target="_blank" rel="noopener noreferrer" className="da-btn-white">
              立即下载 <ArrowRight size={18} />
            </a>
          </div>
        </div>
      </section>

      <footer className="da-footer">
        <div className="da-shell da-footer-in">
          <span>© 2026 anything contributors · MIT License</span>
          <div>
            <a href={LINKS.releases} target="_blank" rel="noopener noreferrer">历史版本</a>
            <a href={LINKS.license} target="_blank" rel="noopener noreferrer">许可证</a>
          </div>
        </div>
      </footer>
    </div>
  )
}
