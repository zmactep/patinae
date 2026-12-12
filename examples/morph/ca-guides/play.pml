load "source.pdb", start_pose
load "target.pdb", end_pose

morph motion, start_pose, end_pose, steps=59, anchors=ca
disable start_pose
disable end_pose
hide everything, motion
show sticks, motion

set_color ice, [114, 147, 191]
color ice, motion
set stick_radius, 0.17
show cartoon, motion
set_color frost, [44, 178, 178]
set cartoon_color, frost
show spheres, motion and name CA
set sphere_scale, 0.3
set_color honey, [241, 150, 43]
color honey, motion and name CA
orient motion
zoom motion, buffer=-3

set movie_fps, 24
mset 1 -61 60 -2
frame 1
mplay
