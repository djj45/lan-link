// This worker handles only image blobs that have already been authenticated.
// Keep codec work off both the input/render loop and the ordered socket loop.
const scope = self as unknown as {
  onmessage: (event: MessageEvent<Blob>) => void;
  postMessage(data: ImageBitmap | null, transfer?: Transferable[]): void;
};

scope.onmessage = async ({ data }) => {
  let image: ImageBitmap | undefined;
  try {
    image = await createImageBitmap(data);
    scope.postMessage(image, [image]);
  } catch {
    image?.close();
    scope.postMessage(null);
  }
};
export {};
