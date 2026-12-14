const $ = selector => document.querySelector(selector);
const errors = {
  storage: 'Horizon could not save the account. Check that the launcher has access to its data folder.',
  busy: 'The server has reached its session limit. Try again later.',
  expired: 'Your session expired. Please sign in again.',
  launcher: 'Horizon Launcher could not complete sign-in. Try again.',
  name: 'Use up to 16 letters, numbers or underscores.',
  invite: 'That access code is invalid. Check your invitation and try again.',
  profile: 'We could not verify a Java Edition profile for this account.',
  cancelled: 'Sign-in cancelled.',
  microsoft: 'Microsoft could not complete sign-in.',
  xbox: 'Xbox Live could not sign in this account.',
  minecraft: 'Minecraft Services could not complete sign-in.',
  registration: 'Minecraft Services refused access. Check the bridge’s application registration.',
  rate: 'Too many sign-ins. Wait a minute and try again.',
  privileges: 'Multiplayer is unavailable for this account.',
  unavailable: 'Could not reach the sign-in service. Try again later.',
};

const launchKey = new URLSearchParams(location.hash.slice(1)).get('launch');
if (launchKey) history.replaceState(null, '', location.pathname);

let timer;
$('#copy').addEventListener('click', async () => {
  const code = $('#device output');
  try {
    await navigator.clipboard.writeText(code.value);
    $('#copy').textContent = 'Copied';
  } catch {
    const range = document.createRange();
    range.selectNodeContents(code);
    const selection = getSelection();
    selection.removeAllRanges();
    selection.addRange(range);
    $('#waiting').textContent = 'Copy the selected code, then enter it on Microsoft’s page.';
  }
});
$('#login').addEventListener('submit', () => {
  $('#login button').disabled = true;
  $('#login button').textContent = 'Signing in…';
});

function failed() {
  $('#heading').textContent = 'Multiplayer unavailable';
  $('#message').textContent = 'You can still play your singleplayer worlds.';
  for (const id of ['#login', '#logout', '#device', '#play', '#error']) $(id).hidden = true;
  $('#retry').hidden = $('#offline').hidden = false;
}

async function checkSignIn() {
  const response = await fetch('/device', { method: 'POST' });
  if (response.redirected) return location.replace(response.url);
  if (!response.ok) throw Error('Sign-in unavailable');
  const { wait } = await response.json();
  timer = setTimeout(() => checkSignIn().catch(failed), wait * 1000);
}

async function refresh() {
  clearTimeout(timer);
  $('#retry').hidden = true;
  const response = await fetch('/session');
  if (!response.ok) throw Error('Session unavailable');
  const { name, mode, device, error: resumeError } = await response.json();
  const launch = mode === 'launch';
  if (launch && launchKey && !name) {
    const response = await fetch('/login', {
      method: 'POST', body: new URLSearchParams({ launch: launchKey }),
    });
    if (!response.redirected) throw Error('Game handoff failed');
    return location.replace(response.url);
  }
  const guest = mode === 'guest';
  const invite = mode === 'invite';
  $('#login button').disabled = false;
  $('#login button').textContent = guest ? 'Continue as guest' : invite ? 'Use invitation' : 'Sign in with Microsoft';
  $('#offline').hidden = !!name || !!device;
  $('#login').hidden = launch || !!name || !!device;
  $('#play').hidden = !name;
  $('#logout').hidden = !name && !device;
  $('#logout button').textContent = device ? 'Cancel sign-in' : guest ? 'Change name' : 'Sign out';
  $('#device').hidden = !device;
  $('#device output').value = device?.code ?? '';
  $('#copy').textContent = 'Copy';
  if (device) {
    $('#device a').href = device.link;
    checkSignIn().catch(failed);
  }
  $('#guest').hidden = $('#guest input').disabled = !guest;
  $('#invite').hidden = $('#invite input').disabled = !invite;
  $('#invite input').value = '';
  $('#heading').textContent = name ? 'Ready to play' : device ? 'Finish signing in' : guest ? 'Play as a guest' : 'Sign in';
  if (name) {
    $('#message').textContent = (guest ? 'Playing as ' : 'Signed in as ') + name;
  } else if (device) {
    $('#message').textContent = 'Enter this code on Microsoft’s page, then return here. Keep the code private.';
  } else if (launch) {
    $('#message').textContent = 'Open the private game link from your launcher. Each link works once.';
  } else if (guest) {
    $('#message').textContent = 'Choose a name for this local game.';
  } else if (invite) {
    $('#message').textContent = 'Enter the invitation from your server host.';
  } else {
    $('#message').textContent = 'Use the Microsoft account you play Minecraft Java Edition with.';
  }
  $('#error').hidden = true;
  const error = new URLSearchParams(location.search).get('error') || (!device && resumeError);
  if (error) {
    $('#error').textContent = Object.hasOwn(errors, error) ? errors[error] : 'Could not sign in.';
    $('#error').hidden = false;
    history.replaceState(null, '', '/');
  }
}

// Keep the unused launch key in this page after removing it from the URL.
const retry = () => refresh().catch(failed);
$('#retry').addEventListener('click', retry);
addEventListener('pageshow', retry);
addEventListener('pagehide', () => clearTimeout(timer));
