load model.xyz, mol
hide everything
show spheres, mol
orient mol
viewport 160, 90
color red, mol
set opaque_background, off
set ray_opaque_background, 0
ray 320, 180, 2, ray-red.png
set orthoscopic, on
ray 320, 180, 2, ortho-ray.png
png ortho-raster.png, 320, 180
set orthoscopic, off
ray 320, 180, 2
png ray-stored.png
scene RayHome, store
color blue, mol
ray 320, 180, 2, ray-blue.png
turn y, 65
ray 320, 180, 2, ray-rotated.png
scene RayHome
ray 320, 180, 2, ray-restored.png
