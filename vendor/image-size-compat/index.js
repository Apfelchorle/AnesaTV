const fs = require("fs");
const { imageSize } = require("image-size-core");

/* Legacy image-size 0.x callback API used by appdmg. */
function sizeOf(input, callback) {
  if (typeof callback !== "function") {
    return imageSize(input);
  }
  if (typeof input === "string") {
    fs.promises
      .readFile(input)
      .then((buffer) => callback(null, imageSize(buffer)))
      .catch((error) => callback(error));
    return;
  }
  try {
    callback(null, imageSize(input));
  } catch (error) {
    callback(error);
  }
}

sizeOf.imageSize = imageSize;
module.exports = sizeOf;
