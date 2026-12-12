load "4hhb.cif", hb
set orthoscopic, on
set_color frost, [44, 178, 178]
set_color honey, [241, 150, 43]
set_color cornflower, [70, 137, 222]
set_color ruby, [229, 86, 107]
set_color sun, [255, 202, 79]

set ambient, 0.21
set specular, 0.68
set depth_cue, off

hide everything
show cartoon, polymer
color frost, chain A
color cornflower, chain C
color ruby, chain B
color honey, chain D
show sticks, resn HEM
color atomic, resn HEM
color sun, resn HEM and elem C
show spheres, elem Fe
set sphere_scale, 0.55
set stick_radius, 0.24

orient polymer
zoom polymer, buffer=-5
set ray_opaque_background, 0
ray 1120, 1120, antialias=3, filename=cartoon.png

hide cartoon
show surface, polymer
ray 980, 980, antialias=2, filename=surface.png
