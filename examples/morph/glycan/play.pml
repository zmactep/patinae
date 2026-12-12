load "source.pdb", start_pose
load "target.pdb", end_pose

morph motion, start_pose, end_pose, steps=59
disable start_pose
disable end_pose
hide everything, motion
show sticks, motion

set_color frost, [44, 178, 178]
color frost, motion
set_color coral, [240, 91, 80]
color coral, motion and elem O
set_color honey, [241, 150, 43]
color honey, motion and elem N
set stick_radius, 0.21
show spheres, motion
set sphere_scale, 0.21
orient motion
zoom motion, buffer=0.8

set movie_fps, 24
mset 1 -61 60 -2
frame 1
mplay
