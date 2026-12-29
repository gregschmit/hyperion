{
  const form = document.getElementById('passkey');
  const button = form.querySelector('button');
  const status = document.getElementById('passkey-status');
  const name = form.elements.namedItem('name');
  // Only the sign-in page has the form for a sign-in code.
  const codeForm = document.getElementById('sign-in-code');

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
      // A new passkey shows on the Passkeys page. This page can be the answer to a form,
      // which has no page at its address.
      if (name) return location.replace('/passkeys');
      const next = new URL(location.href);
      next.searchParams.delete('token');
      // The page that refused a sign-in code is at that form's address, which shows nothing.
      if (codeForm && next.pathname === codeForm.getAttribute('action')) next.pathname = '/';
      location.replace(next);
    } catch (error) {
      status.textContent = error.name === 'NotAllowedError'
        ? 'Passkey prompt canceled or timed out. Try again, or use a sign-in code.'
        : error.message;
      button.disabled = false;
    }
  });

  // A link to the Passkeys page can carry a sign-in code after the `#`, which a browser
  // sends to no server. Take the code out of the address. The sign-in page types it in,
  // and the person then sends it. A browser that's signed in needs no code.
  function typeCode() {
    const code = new URLSearchParams(location.hash.slice(1)).get('code');
    if (!code) return;
    history.replaceState(null, '', location.pathname + location.search);
    if (!codeForm) return;
    codeForm.elements.namedItem('code').value = code;
    codeForm.querySelector('button').focus();
  }
  typeCode();
  // A tab that's on this page already loads nothing for an address that differs after
  // the `#` only.
  addEventListener('hashchange', typeCode);
}
