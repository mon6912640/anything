# anything 官网（site/）

anything 的官方项目展示站，计划部署在 GitHub Pages：`https://mon6912640.github.io/anything/`。

## 技术栈与风格

- React 19 + TypeScript + Vite 7 + Tailwind CSS 3 + `lucide-react` 图标。
- 视觉风格：天蓝叠窗风（参考 Listary / Flow Launcher 的版式语言）——白底大留白、黄色荧光笔高亮标题、双窗口叠放在浅蓝有机色块上、左右交替彩色色块托实拍图，搭配 Flow 式两行下载胶囊按钮。
- `vite.config.ts` 配置了 `base: './'` 并附带 `public/.nojekyll`，适配 GitHub Pages 子路径 `/anything/`。

## 目录结构

- `public/`：`icon-*.png` 网站图标与 `images/` 下的真机实拍截图（隔离数据目录实拍，非用户真实索引）。
- `src/data/`：页面文案、对比项、格式说明与链接数据。
- `src/components/`：`CodeBlock`（代码块复制）、`CopyChip`（语法点击复制）。
- `src/App.tsx`：整页结构（Hero 双窗口叠放、性能条、三段左右交替实拍、Everything 对比与点击复制语法、`ae` 命令行、下载 CTA）。
- `src/site.css`：页面完整样式（`.da-*` 页面与组件、`.cb-*` 代码块）。

## 本地运行与构建

```bash
npm ci
npm run dev -- --port 7100   # 开发预览，--port/--host 由命令行参数传入
npm run build                # tsc -b && vite build，产物在 site/dist/
```

## 自动部署

由根目录 `.github/workflows/pages.yml` 负责：推送到 `main` 且改动 `site/**` 时，CI 在 `site/` 下执行 `npm ci && npm run build` 并把 `site/dist` 发布到 GitHub Pages（仓库 Settings → Pages 的 Source 已设为 GitHub Actions）。
