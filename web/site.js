const get = id => document.getElementById(id);
const median = values => [...values].sort((a,b) => a-b)[Math.floor(values.length/2)];
const mean = values => Math.round(values.reduce((a,b) => a+b,0)/values.length);
const reduced = matchMedia('(prefers-reduced-motion: reduce)');

const {runs, version, previous} = benchmark;
const charts = [
  // Un solo tiempo por programa: la media de lo que tarda en cada prueba.
  ['Abrir una ventana', previous.version, version, [
    mean(runs.map(([,windows]) => median(windows))),
    mean(runs.map(([path]) => previous.times[path])),
    mean(runs.map(([,,rastro]) => median(rastro)))
  ]],
  ...measured.tasks.map(([name,...samples]) => [name, measured.previous, measured.version, samples.map(median)])
];
const human = ms => ms < 1000 ? Math.round(ms) + ' ms'
  : (ms/1000).toLocaleString('es-CL', {minimumFractionDigits:1, maximumFractionDigits:1}) + ' s';
const make = (tag, text = '', ...inside) => {
  const node = document.createElement(tag);
  node.append(text, ...inside);
  return node;
};
// Al llegar a un gráfico, cada barra tarda lo mismo que lo medido.
const watcher = new IntersectionObserver(entries => entries.filter(entry => entry.isIntersecting).forEach(({target}) => {
  watcher.unobserve(target);
  target.querySelectorAll('i').forEach(bar =>
    bar.animate([{transform:'scaleX(0)'},{transform:bar.style.transform}], {duration:+bar.dataset.ms}));
}), {threshold:.6});
charts.forEach(([title,before,now,times]) => {
  const chart = make('div', '', make('h3', title));
  times.forEach((time,i) => {
    const bar = make('i');
    bar.dataset.ms = time;
    bar.style.transform = 'scaleX(' + time/Math.max(...times) + ')';
    const name = i ? make('span', 'Rastro ', make('small', i === 1 ? before : now)) : make('span', 'Windows');
    const track = make('div', '', bar);
    track.className = 'track';
    const row = make('div', '', name, make('b', human(time)), track);
    row.className = 'row';
    chart.append(row);
  });
  get('charts').append(chart);
  if (!reduced.matches) watcher.observe(chart);
});

document.addEventListener('keydown', event => {
  if (event.code === 'Space' && !event.repeat && !reduced.matches && event.target === document.body) {
    const key = document.querySelector('kbd');
    key.classList.add('down');
    setTimeout(() => key.classList.remove('down'),160);
  }
});

// La descarga sigue funcionando sin JS y si GitHub limita las consultas.
async function refreshRelease() {
  const link = get('release');
  const fallback = 'Ver la última versión en GitHub ↗';
  try {
    const response = await fetch('https://api.github.com/repos/MLA-ex3tav/Rastro/releases/latest',
      {signal:AbortSignal.timeout(6000), credentials:'omit'});
    if (!response.ok) throw new Error();
    const release = await response.json();
    const asset = release.assets.find(item => item.name === 'Rastro-Instalador.exe');
    if (!/^v\d+\.\d+\.\d+$/.test(release.tag_name) || !asset?.size || release.prerelease || release.draft) throw new Error();
    const date = new Intl.DateTimeFormat('es-CL',{dateStyle:'medium'}).format(new Date(release.published_at));
    const size = (asset.size/1e6).toLocaleString('es-CL',{maximumFractionDigits:1});
    link.textContent = [release.tag_name, size + ' MB', date].join(' · ') + ' ↗';
  } catch {
    link.textContent = fallback;
  }
}
refreshRelease();
setInterval(() => { if (!document.hidden) refreshRelease(); }, 30*60*1000);