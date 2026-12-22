document.addEventListener("submit", (event) => {
  const question = event.target.dataset.confirm;
  if (question && !confirm(question)) event.preventDefault();
});

const devices = document.getElementById("devices");
if (devices) {
  setInterval(async () => {
    const response = await fetch("/devices").catch(() => null);
    if (response?.redirected) location.reload(); // Logged out.
    else if (response?.ok) devices.innerHTML = await response.text();
  }, 5000);
}
