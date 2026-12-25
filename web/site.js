const get = id => document.getElementById(id);
const median = values => [...values].sort((a,b) => a-b)[Math.floor(values.length/2)];
const rows = [...document.querySelectorAll('.row')];
const reduced = matchMedia('(prefers-reduced-motion: reduce)');
const scale = Math.max(...benchmark.runs.flatMap(([,a,b]) => [median(a),median(b)]));
get('tested').textContent = 'v' + benchmark.version;
get('testDate').textContent = new Intl.DateTimeFormat('es-CL', {dateStyle:'long'})
  .format(new Date(benchmark.date + 'T12:00:00'));
let selected = 1;

function show(index, replay = false) {
  selected = index;
  const [path, explorer, rastro] = benchmark.runs[index];
  const times = [median(explorer),median(rastro)];
  Array.from(get('paths').children).forEach((button,i) => {
    button.setAttribute('aria-pressed', String(i === index));
  });
  rows.forEach((row,i) => {
    const bar = row.querySelector('i');
    bar.getAnimations().forEach(animation => animation.cancel());
    const end = 'scaleX(' + times[i]/scale + ')';
    const start = replay ? 'scaleX(0)' : bar.style.transform;
    bar.style.transform = end;
    row.querySelector('b').textContent = times[i] + ' ms';
    if (start && (replay || !reduced.matches)) {
      bar.animate([{transform:start},{transform:end}], {
        duration:replay ? times[i] : 240, easing:replay ? 'linear' : 'ease-out'
      });
    }
  });
  const diff = times[0] - times[1];
  get('saving').textContent = diff === 0 ? 'Mismo tiempo de apertura'
    : Math.abs(diff) + ' ms ' + (diff > 0 ? 'menos' : 'más') + ' con Rastro';
  const prior = benchmark.previous;
  const old = prior?.times[path];
  let trend = '';
  if (old > 0) {
    const delta = times[1] - old;
    const percent = (Math.abs(delta) * 100 / old).toLocaleString('es-CL', {maximumFractionDigits: 1});
    const comparison = delta === 0 ? 'Sin cambios' : percent + ' % ' + (delta < 0 ? 'menos' : 'más') + ' de espera';
    const label = prior.version === benchmark.version ? 'la prueba anterior' : 'Rastro ' + prior.version;
    trend = comparison + ' frente a ' + label + ' (' + old + ' ms)';
  }
  get('change').textContent = trend;
  get('samples').textContent = path + ' · milisegundos\nExplorador  ' + explorer.join(' · ') + '\nRastro      ' + rastro.join(' · ');
}
benchmark.runs.forEach(([path],i) => {
  const button = document.createElement('button');
  button.textContent = path;
  button.onclick = () => show(i);
  get('paths').append(button);
});
show(selected);
get('play').onclick = () => show(selected,true);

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