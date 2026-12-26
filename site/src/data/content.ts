export const LINKS = {
  repo: 'https://github.com/mon6912640/anything',
  releaseLatest: 'https://github.com/mon6912640/anything/releases/latest',
  releases: 'https://github.com/mon6912640/anything/releases',
  readme: 'https://github.com/mon6912640/anything/blob/main/README.md',
  license: 'https://github.com/mon6912640/anything/blob/main/LICENSE',
  mxrunSite: 'https://mon6912640.github.io/MxRun/',
  mxrunRepo: 'https://github.com/mon6912640/MxRun',
}

export const BENCHMARKS = [
  { value: '< 1 s', label: '重启加载索引即可搜索' },
  { value: '~11 ms', label: '207 万索引取前 20 条' },
  { value: '~5 ms', label: '指定目录关键词查询' },
  { value: '0.15 s', label: '90 万条结果列出（清空约 0.1s）' },
]

export const VS_EVERYTHING = [
  { aspect: '权限服务', other: '读 MFT 通常需管理员/服务', ours: '免管理员、免服务' },
  { aspect: '首次建索引', other: '直读 MFT，首次更快', ours: '遍历稍慢，但边扫边搜' },
  { aspect: '拼音首字母', other: '以英文关键词为主', ours: '内置 xmwj → 项目文件' },
  { aspect: '筛选排除', other: '主要手写语法', ours: '彩色卡片 + 右键排除' },
  { aspect: '看图预览', other: '系统缩略图为主', ours: 'PSD / DDS / SVG 直接解码' },
  { aspect: '受限部署', other: '服务与权限受限', ours: '便携免依赖，不写 HKLM' },
]

export const FORMATS = [
  { ext: 'PSD / PSB', support: '内置解码（需“最大兼容”保存）' },
  { ext: 'DDS', support: '内置解码（不含 BC6H / BC7）' },
  { ext: 'TGA', support: '内置解码（支持透明通道）' },
  { ext: 'SVG', support: '内置渲染常用图形' },
  { ext: 'PNG / JPG / GIF 等', support: '系统图片组件解码' },
  { ext: 'WebP / HEIC / AVIF', support: '需系统已装图片扩展' },
  { ext: '其他格式', support: '借用资源管理器缩略图' },
]

export const CMD_SNIPPETS = {
  cmd: `ae -n 20 -s date -desc ext:log dm:today
ae -json -size *.psd > psd.json
ae -count file: size:>1gb
ae -csv -size -out list.csv *.psd`,
  powershell: `ae -n 20 ext:psd -s date -desc
ae -count file: size:>100mb dm:today
ae -offline -count folder:`,
  python: `import os
name = r"\\\\.\\pipe\\anything-" + os.environ["USERNAME"]
with open(name, "r+b", buffering=0) as p:
    p.write("q\\t*.psd\\nsort\\tdate\\ndesc\\t1\\nmax\\t10\\n\\n".encode("utf-8"))
    for line in p.read().decode("utf-8").splitlines()[1:]:
        kind, size, mtime, path = line.split("\\t", 3)
        print(path)`,
}

export const SYNTAX_LIST = [
  { q: 'xmwj', desc: '拼音首字母搜“项目文件”' },
  { q: '海报 !初稿', desc: '包含“海报”，排除“初稿”' },
  { q: '海报|邀请函', desc: '包含任一关键词（OR）' },
  { q: '*.psd', desc: '通配符匹配文件名' },
  { q: 'ext:png;jpg', desc: '只看 png 或 jpg' },
  { q: 'size:>10mb', desc: '大于 10MB（支持区间）' },
  { q: 'dm:today', desc: '今天修改（支持 week 等）' },
  { q: 'under:D:\\Work', desc: '限定目录（字面路径）' },
  { q: 'dirpath:src', desc: '只匹配目录路径，不含文件名' },
  { q: 'path:设计素材', desc: '在完整路径中匹配' },
  { q: 'file:', desc: '只看文件（folder: 文件夹）' },
  { q: 'regex:海报.*\\.psd$', desc: '正则匹配文件名' },
]
