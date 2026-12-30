// Prepend a labelled banner so TypeDoc pages are visibly distinct from the rustdoc tree.
(() => {
  const banner = document.createElement('div')
  banner.className = 'api-site-banner api-site-banner--typescript'
  banner.setAttribute('role', 'note')
  banner.innerHTML = [
    '<span class="api-site-banner__label">TypeDoc documentation</span>',
    '<span class="api-site-banner__detail">JavaScript / TypeScript API and guides for <code>@retorquere/bibtex-parser</code></span>',
    '<a class="api-site-banner__link" href="https://retorquere.github.io/bibtex-parser/rust/">Rust API (rustdoc) &rarr;</a>',
  ].join('')
  document.body.prepend(banner)
})()
