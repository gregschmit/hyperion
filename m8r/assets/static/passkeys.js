{
  const form = document.getElementById('passkey');
  const button = form.querySelector('button');
  const status = document.getElementById('passkey-status');
  const name = form.elements.namedItem('name');

  async function post(step, data) {
    const response = await fetch(form.action + '/' + step, {
      method: 'POST',
      headers: {'Content-Type': 'application/json'},
      body: JSON.stringify(data)
    });
    if (!response.ok) {
      const error = await response.json().catch(() => ({}));
      throw new Error(error.description || 'Could not verify the passkey. Try again.');
    }
    return response.json();
  }

  if (!window.PublicKeyCredential?.parseCreationOptionsFromJSON ||
      !PublicKeyCredential.parseRequestOptionsFromJSON || !PublicKeyCredential.prototype.toJSON) {
    status.textContent = 'Passkeys need a recent browser and HTTPS or localhost.';
  } else {
    button.disabled = false;
  }

  form.addEventListener('submit', async event => {
    event.preventDefault();
    button.disabled = true;
    status.textContent = 'Follow the prompt on your device.';
    try {
      const { publicKey } = await post('start', name ? {name: name.value} : {});
      const credential = name
        ? await navigator.credentials.create({publicKey: PublicKeyCredential.parseCreationOptionsFromJSON(publicKey)})
        : await navigator.credentials.get({publicKey: PublicKeyCredential.parseRequestOptionsFromJSON(publicKey)});
      await post('finish', credential);
      const next = new URL(location.href);
      next.searchParams.delete('token');
      location.replace(next);
    } catch (error) {
      status.textContent = error.name === 'NotAllowedError'
        ? 'Passkey prompt canceled or timed out. Try again or use an access link.'
        : error.message;
      button.disabled = false;
    }
  });
}
