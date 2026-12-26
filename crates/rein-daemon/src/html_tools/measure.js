function () {
  var root = document.documentElement;
  var body = document.body;
  var height = root.getBoundingClientRect().height;
  if (body) height = Math.max(height, body.getBoundingClientRect().bottom + window.scrollY);
  if (root.scrollHeight > window.innerHeight) height = Math.max(height, root.scrollHeight);
  var width = Math.max(root.scrollWidth, body ? body.scrollWidth : 0);
  return { width: Math.ceil(width), height: Math.ceil(height) };
}
