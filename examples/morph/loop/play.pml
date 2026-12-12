load "source.pdb", start_pose
load "target.pdb", end_pose

morph motion, start_pose, end_pose, steps=59, loop=(start_pose and resi 3-7)
disable start_pose
disable end_pose
hide everything, motion
show sticks, motion

set_color ice, [114, 147, 191]
color ice, motion
set_color honey, [241, 150, 43]
color honey, motion and resi 3-7
show spheres, motion and name CA
set stick_radius, 0.21
set sphere_scale, 0.3
orient motion
turn z, 90
turn x, 19
zoom motion, buffer=-0.9

set movie_fps, 24
mset 1 -61 60 -2
frame 1
mplay
