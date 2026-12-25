const get = id => document.getElementById(id);
const median = values => [...values].sort((a,b) => a-b)[Math.floor(values.length/2)];
const mean = values => Math.round(values.reduce((a,b) => a+b,0)/values.length);
const reduced = matchMedia('(prefers-reduced-motion: reduce)');

// Un solo tiempo por programa: la media de lo que tarda en cada prueba.
const {runs, version, previous} = benchmark;
const bars = [
  ['', mean(runs.map(([,windows]) => median(windows)))],
  [previous.version, mean(runs.map(([path]) => previous.times[path]))],
  [version, mean(runs.map(([,,rastro]) => median(rastro)))]
];
const scale = Math.max(...bars.map(([,time]) => time));
document.querySelectorAll('.row').forEach((row,i) => {
  const [name,time] = bars[i];
  const bar = row.querySelector('i');
  if (name) row.querySelector('small').textContent = name;
  row.querySelector('b').textContent = time + ' ms';
  bar.style.transform = 'scaleX(' + time/scale + ')';
});
// Al llegar al gráfico, cada barra tarda lo mismo que lo medido.
if (!reduced.matches) new IntersectionObserver((entries,observer) => {
  if (!entries.some(entry => entry.isIntersecting)) return;
  observer.disconnect();
  document.querySelectorAll('.row i').forEach((bar,i) =>
    bar.animate([{transform:'scaleX(0)'},{transform:bar.style.transform}], {duration:bars[i][1]}));
}, {threshold:.6}).observe(get('chart'));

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